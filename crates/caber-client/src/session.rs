use crate::{
    profile::{Bookmark, Protocol},
    ts3::{self, TeamSpeakBackend},
    wire,
};
use anyhow::{Context, Result, bail, ensure};
use caber_proto::{
    DEFAULT_PORT,
    codec::Packet,
    identity::{Identity, TLS_EXPORTER_LABEL},
    packets::{ClientPacket as C, ServerPacket as S, *},
    voice::{self, Route, VoiceHeader},
};
use quinn::{Connection, ConnectionError, Endpoint, crypto::rustls::QuicClientConfig};
use rustls::{
    DigitallySignedStruct, Error, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use std::{
    collections::{BTreeMap, VecDeque},
    net::{IpAddr, SocketAddr},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{sync::mpsc, task::JoinSet, time::timeout};

/// A separate pin per endpoint. The server issues a self-signed certificate for
/// localhost. Validate the pin AND delegate certificate/signature checks to WebPKI.
#[derive(Debug)]
struct Pin {
    expected: blake3::Hash,
    seen: OnceLock<blake3::Hash>,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for Pin {
    fn verify_server_cert(
        &self,
        end: &CertificateDer<'_>,
        chain: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let hash = blake3::hash(end.as_ref());
        let _ = self.seen.set(hash);
        if hash != self.expected {
            return Err(Error::General("TLS pin mismatch".into()));
        }
        let mut roots = rustls::RootCertStore::empty();
        roots.add(end.clone().into_owned())?;
        rustls::client::WebPkiServerVerifier::builder_with_provider(
            Arc::new(roots),
            self.provider.clone(),
        )
        .build()
        .map_err(|e| Error::General(e.to_string()))?
        .verify_server_cert(end, chain, name, ocsp, now)
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        sig: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            sig,
            &self.provider.signature_verification_algorithms,
        )
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        sig: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            sig,
            &self.provider.signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[derive(Debug)]
pub struct Refused(pub String);
impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Refused {}

#[derive(Debug)]
pub struct CertificateMismatch(pub String);
impl std::fmt::Display for CertificateMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Verify the cert.der BLAKE3 fingerprint with the server owner: {}",
            self.0
        )
    }
}

fn address(input: &str) -> Result<String> {
    let text = input.trim();
    ensure!(!text.is_empty(), "Empty address");
    if let Ok(ip) = text.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, DEFAULT_PORT).to_string());
    }
    if !text.contains(':') || text.ends_with(']') {
        return Ok(format!("{text}:{DEFAULT_PORT}"));
    }
    Ok(text.into())
}

async fn dial(server: &Bookmark) -> Result<(Endpoint, Connection)> {
    let expected = if server.fingerprint.is_empty() {
        blake3::Hash::from([0; 32])
    } else {
        blake3::Hash::from_hex(&server.fingerprint)
            .map_err(|_| Refused("Invalid BLAKE3 format".into()))?
    };
    let addrs = tokio::net::lookup_host(address(&server.address)?).await?;
    let mut last = anyhow::anyhow!("No IP address resolved for {}", server.address);
    for addr in addrs.take(6) {
        // Keep the same ring backend as Quinn and the server on Rust 1.85.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let pin = Arc::new(Pin {
            expected,
            seen: OnceLock::new(),
            provider: provider.clone(),
        });
        let tls = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .dangerous()
            .with_custom_certificate_verifier(pin.clone())
            .with_no_client_auth();
        let mut cfg = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls)?));
        let mut transport = quinn::TransportConfig::default();
        transport
            .keep_alive_interval(Some(Duration::from_secs(5)))
            .max_idle_timeout(Some(Duration::from_secs(18).try_into()?))
            .max_concurrent_bidi_streams(0u32.into())
            .max_concurrent_uni_streams(0u32.into())
            .datagram_receive_buffer_size(Some(131072))
            .datagram_send_buffer_size(8192)
            .receive_window(1048576u32.into())
            .stream_receive_window(262144u32.into())
            .send_window(524288);
        cfg.transport_config(Arc::new(transport));
        let bind = if addr.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        };
        let endpoint = match wire::endpoint(bind.parse()?, None) {
            Ok(e) => e,
            Err(e) => {
                last = e.into();
                continue;
            }
        };
        match timeout(
            Duration::from_secs(5),
            endpoint.connect_with(cfg, addr, "localhost")?,
        )
        .await
        {
            Ok(Ok(conn)) => return Ok((endpoint, conn)),
            Ok(Err(e)) => {
                if let Some(actual) = pin.seen.get() {
                    if *actual != expected {
                        return Err(anyhow::Error::new(Refused(
                            "TLS: fingerprint not verified".into(),
                        ))
                        .context(CertificateMismatch(actual.to_string())));
                    }
                    return Err(Refused(format!("TLS: {e}")).into());
                }
                last = e.into();
            }
            Err(_) => last = anyhow::anyhow!("Connection to {addr} timed out"),
        }
    }
    Err(last)
}

#[derive(Clone, Copy, Debug, Default)]
pub struct NetStats {
    pub rtt: Duration,
    pub lost_packets: u64,
    pub sent_packets: u64,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

#[derive(Default, Clone)]
pub struct State {
    pub protocol: Protocol,
    pub session: u32,
    pub name: String,
    pub message: String,
    pub slots: u16,
    pub channels: BTreeMap<u32, Channel>,
    pub groups: BTreeMap<u32, Group>,
    pub members: BTreeMap<u32, Member>,
    pub files: BTreeMap<u32, Vec<FileInfo>>,
    pub bans: BTreeMap<u64, Ban>,
    pub history: VecDeque<(u32, Chat, String, u64)>,
    pub message_count: u64,
    pub sender_names: BTreeMap<u32, String>,
    pub speakers: BTreeMap<u32, Instant>,
}
impl State {
    pub fn me(&self) -> Option<&Member> {
        self.members.get(&self.session)
    }
    pub fn room(&self) -> Option<&Channel> {
        self.channels.get(&self.me()?.channel)
    }
    pub fn sender_name(&self, id: u32) -> String {
        if let Some(m) = self.members.get(&id) {
            return m.nick.clone();
        }
        if let Some(name) = self.sender_names.get(&id) {
            if !name.is_empty() {
                return name.clone();
            }
        }
        if id == 0 {
            "Server".into()
        } else {
            format!("#{id}")
        }
    }
    pub(crate) fn record_message(&mut self, p: &S) -> Result<()> {
        self.update(p)
    }
    fn update(&mut self, p: &S) -> Result<()> {
        match p {
            S::ChannelUpdated(c) => {
                self.channels.insert(c.id, c.clone());
            }
            S::ChannelRemoved(id) => {
                self.channels.remove(id);
                self.files.remove(id);
            }
            S::GroupUpdated(g) => {
                self.groups.insert(g.id, g.clone());
            }
            S::GroupRemoved(id) => {
                self.groups.remove(id);
            }
            S::MemberUpdated(m) => {
                self.members.insert(m.session, m.clone());
            }
            S::MemberRemoved(id) => {
                self.members.remove(id);
                self.speakers.remove(id);
            }
            S::Message {
                sender,
                chat,
                text,
                unix_ms,
            } => {
                if let Some(m) = self.members.get(sender) {
                    self.sender_names.insert(*sender, m.nick.clone());
                }
                self.message_count += 1;
                if self.history.len() >= 256 {
                    self.history.pop_front();
                }
                self.history
                    .push_back((*sender, chat.clone(), text.clone(), *unix_ms));
            }
            S::Poke(sender, text) => {
                if let Some(m) = self.members.get(sender) {
                    self.sender_names.insert(*sender, m.nick.clone());
                }
                let unix_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis() as u64);
                self.message_count += 1;
                if self.history.len() >= 256 {
                    self.history.pop_front();
                }
                self.history
                    .push_back((*sender, Chat::Server, format!("[Poke] {text}"), unix_ms));
            }
            S::BanEntry(id, ban) => {
                self.bans.insert(*id, ban.clone());
            }
            S::FileEntry(room, file) => {
                ensure!(self.channels.contains_key(room), "Unknown file channel");
                let files = self.files.entry(*room).or_default();
                ensure!(files.len() < 1024, "Too many files");
                files.push(file.clone());
            }
            _ => {}
        }
        ensure!(
            self.members.len() <= 1024
                && self.groups.len() <= 256
                && self.channels.len() <= 1024
                && self.bans.len() <= 1024,
            "Server limits exceeded"
        );
        Ok(())
    }
}
pub enum Event {
    Packet(S),
    Voice(VoiceHeader, Vec<u8>, Instant),
    Closed { reason: String, retry: bool },
}
enum Pending {
    Whisper(u32, bool),
    Files(u32),
    Bans,
    Other,
}
struct CaberBackend {
    conn: Connection,
    _endpoint: Endpoint,
    tasks: JoinSet<()>,
    out: mpsc::Sender<C>,
    rx: mpsc::Receiver<S>,
    pending: VecDeque<Pending>,
    whispers: std::collections::BTreeSet<u32>,
    sequence: u32,
}

impl CaberBackend {
    fn closed(&self) -> Event {
        let reason = self.conn.close_reason();
        let retry = !matches!(&reason,Some(ConnectionError::ApplicationClosed(e)) if e.error_code.into_inner()!=0);
        Event::Closed {
            reason: reason.map_or_else(|| "Control stream closed".into(), |e| e.to_string()),
            retry,
        }
    }
}

impl Drop for CaberBackend {
    fn drop(&mut self) {
        self.tasks.abort_all();
        self.conn.close(0u32.into(), b"disconnect");
    }
}

enum Backend {
    Caber(CaberBackend),
    TeamSpeak(Box<TeamSpeakBackend>),
}

pub struct Session {
    pub id: u64,
    pub state: State,
    backend: Backend,
}
static GENERATION: AtomicU64 = AtomicU64::new(1);
impl Session {
    pub async fn connect(
        server: &Bookmark,
        identity: &Identity,
        password: Option<String>,
    ) -> Result<Self> {
        let use_ts =
            server.protocol == Protocol::TeamSpeak || ts3::looks_like_ts_address(&server.address);
        if use_ts {
            return timeout(Duration::from_secs(60), async {
                let (backend, mut state) = TeamSpeakBackend::connect(server, password).await?;
                state.protocol = Protocol::TeamSpeak;
                Ok(Self {
                    id: GENERATION.fetch_add(1, Ordering::Relaxed),
                    state,
                    backend: Backend::TeamSpeak(Box::new(backend)),
                })
            })
            .await?;
        }
        timeout(
            Duration::from_secs(35),
            Self::open(server, identity, password),
        )
        .await?
    }
    async fn open(
        server: &Bookmark,
        identity: &Identity,
        password: Option<String>,
    ) -> Result<Self> {
        let (endpoint, conn) = dial(server).await?;
        let (mut send, mut recv) = conn.open_bi().await?;
        send.set_priority(10)?;
        wire::write(&mut send, &C::Ping(0)).await?;
        let S::Challenge(nonce) = wire::read(&mut recv).await? else {
            bail!("Expected Challenge")
        };
        let mut exporter = [0; 32];
        conn.export_keying_material(&mut exporter, TLS_EXPORTER_LABEL, b"")
            .map_err(|_| anyhow::anyhow!("TLS exporter"))?;
        let login = C::Login {
            proof: identity.sign_challenge(&nonce, &exporter),
            nick: server.nick.clone(),
            os: std::env::consts::OS.into(),
            password,
        };
        if !login.valid() {
            return Err(Refused("Invalid nickname or password".into()).into());
        }
        wire::write(&mut send, &login).await?;
        let mut state = match wire::read(&mut recv).await? {
            S::Welcome {
                session,
                name,
                message,
                slots,
            } => State {
                protocol: Protocol::Caber,
                session,
                name,
                message,
                slots,
                ..Default::default()
            },
            S::Rejected(f) => return Err(Refused(format!("Login rejected: {f:?}")).into()),
            _ => bail!("Expected Welcome"),
        };
        for n in 0..=2304 {
            match wire::read(&mut recv).await? {
                S::SnapshotEnd => break,
                p @ (S::MemberUpdated(_) | S::ChannelUpdated(_) | S::GroupUpdated(_))
                    if n < 2304 =>
                {
                    state.update(&p)?
                }
                _ => bail!("Invalid server snapshot"),
            }
        }
        ensure!(
            state.me().is_some_and(|m| m.uid == identity.uid()) && state.room().is_some(),
            "Session missing from snapshot"
        );
        let (out, mut commands) = mpsc::channel::<C>(64);
        let (input, rx) = mpsc::channel::<S>(128);
        let mut tasks = JoinSet::new();
        tasks.spawn(async move {
            while let Some(p) = commands.recv().await {
                if !matches!(
                    timeout(Duration::from_secs(10), wire::write(&mut send, &p)).await,
                    Ok(Ok(()))
                ) {
                    break;
                }
            }
        });
        tasks.spawn(async move {
            while let Ok(packet) = wire::read(&mut recv).await {
                if input.send(packet).await.is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            id: GENERATION.fetch_add(1, Ordering::Relaxed),
            state,
            backend: Backend::Caber(CaberBackend {
                conn,
                _endpoint: endpoint,
                tasks,
                out,
                rx,
                pending: VecDeque::new(),
                whispers: Default::default(),
                sequence: 0,
            }),
        })
    }
    pub fn command(&mut self, packet: C) -> Result<()> {
        ensure!(
            packet.valid() && !matches!(packet, C::Login { .. } | C::Disconnect),
            "Invalid command"
        );
        match &mut self.backend {
            Backend::TeamSpeak(ts) => ts.command(&mut self.state, packet),
            Backend::Caber(c) => {
                ensure!(c.pending.len() < 128, "Command queue is full");
                let pending = match &packet {
                    C::WhisperList { id, targets } => Pending::Whisper(*id, !targets.is_empty()),
                    C::ListFiles(id) => {
                        ensure!(
                            !c.pending
                                .iter()
                                .any(|p| matches!(p, Pending::Files(n) if n == id)),
                            "File list refresh already in progress"
                        );
                        Pending::Files(*id)
                    }
                    C::ListBans => {
                        ensure!(
                            !c.pending.iter().any(|p| matches!(p, Pending::Bans)),
                            "Ban list refresh already in progress"
                        );
                        Pending::Bans
                    }
                    _ => Pending::Other,
                };
                let reset = match &packet {
                    C::ListFiles(id) => Some(*id),
                    _ => None,
                };
                let bans = matches!(packet, C::ListBans);
                c.out
                    .try_send(packet)
                    .map_err(|_| anyhow::anyhow!("Send queue unavailable"))?;
                if let Some(room) = reset {
                    self.state.files.remove(&room);
                }
                if bans {
                    self.state.bans.clear();
                }
                c.pending.push_back(pending);
                Ok(())
            }
        }
    }
    pub fn stats(&self) -> NetStats {
        match &self.backend {
            Backend::TeamSpeak(ts) => ts.stats(),
            Backend::Caber(c) => {
                let s = c.conn.stats();
                NetStats {
                    rtt: s.path.rtt,
                    lost_packets: s.path.lost_packets,
                    sent_packets: s.path.sent_packets,
                    rx_bytes: s.udp_rx.bytes,
                    tx_bytes: s.udp_tx.bytes,
                }
            }
        }
    }
    pub fn mtu(&self) -> usize {
        match &self.backend {
            Backend::TeamSpeak(ts) => ts.mtu(),
            Backend::Caber(c) => c
                .conn
                .max_datagram_size()
                .unwrap_or(0)
                .saturating_sub(voice::HEADER_LEN)
                .min(voice::MAX_OPUS_BYTES),
        }
    }
    pub fn has_whisper(&self, id: u32) -> bool {
        match &self.backend {
            Backend::TeamSpeak(_) => false,
            Backend::Caber(c) => {
                c.whispers.contains(&id)
                    && !c
                        .pending
                        .iter()
                        .any(|p| matches!(p, Pending::Whisper(n, _) if *n == id))
            }
        }
    }
    pub fn transmit(&mut self, route: Route, payload: &[u8]) -> Result<()> {
        match &mut self.backend {
            Backend::TeamSpeak(ts) => ts.transmit(&mut self.state, route, payload),
            Backend::Caber(c) => {
                let mtu = c
                    .conn
                    .max_datagram_size()
                    .unwrap_or(0)
                    .saturating_sub(voice::HEADER_LEN)
                    .min(voice::MAX_OPUS_BYTES);
                ensure!(
                    (1..=mtu).contains(&payload.len()),
                    "Invalid Opus frame size"
                );
                let me = self.state.me().context("Missing local session")?;
                ensure!(
                    !me.status.muted && !me.status.deafened && !me.status.away,
                    "Transmission is disabled"
                );
                match route {
                    Route::Channel(room) => ensure!(room == me.channel, "Different channel"),
                    Route::Whisper(id) => {
                        let has = c.whispers.contains(&id)
                            && !c
                                .pending
                                .iter()
                                .any(|p| matches!(p, Pending::Whisper(n, _) if *n == id));
                        ensure!(has, "Whisper list not confirmed");
                    }
                }
                let mut bytes = vec![0; voice::HEADER_LEN + payload.len()];
                VoiceHeader {
                    sender: self.state.session,
                    sequence: c.sequence,
                    route,
                }
                .write(&mut bytes)?;
                bytes[voice::HEADER_LEN..].copy_from_slice(payload);
                if let Err(e) = c.conn.send_datagram(bytes.into()) {
                    // A route MTU change or a concurrent disconnect may race the
                    // media tick. Let next() report the close and drive reconnection.
                    if matches!(
                        e,
                        quinn::SendDatagramError::TooLarge
                            | quinn::SendDatagramError::ConnectionLost(_)
                    ) {
                        return Ok(());
                    }
                    return Err(e.into());
                }
                c.sequence = c.sequence.wrapping_add(1);
                self.state
                    .speakers
                    .insert(self.state.session, Instant::now());
                Ok(())
            }
        }
    }
    /// Cancellation-safe: only a dedicated reader consumes partial stream frames.
    pub async fn next(&mut self) -> Result<Event> {
        match &mut self.backend {
            Backend::TeamSpeak(ts) => ts.next(&mut self.state).await,
            Backend::Caber(c) => loop {
                tokio::select! {
                    message=c.rx.recv()=>{
                        let Some(p)=message else{return Ok(c.closed())};
                        match &p{
                            S::Disconnected(reason)=>return Ok(Event::Closed{reason:reason.clone(),retry:false}),
                            S::Accepted|S::Rejected(_)|S::Pong(_)=>{
                                let pending=c.pending.pop_front().context("Response without matching command")?;
                                if let Pending::Whisper(id,enabled)=pending{
                                    if enabled&&matches!(p,S::Accepted){c.whispers.insert(id);}else{c.whispers.remove(&id);}
                                }
                            }
                            S::Challenge(_)|S::Welcome{..}|S::SnapshotEnd=>bail!("Duplicate session login"),
                            _=>self.state.update(&p)?
                        }
                        return Ok(Event::Packet(p));
                    }
                    incoming=c.conn.read_datagram()=>{
                        let Ok(bytes)=incoming else{return Ok(c.closed())};
                        let Ok((h,data))=voice::parse(&bytes) else{continue};
                        let Some(peer)=self.state.members.get(&h.sender) else{continue};
                        if h.sender==self.state.session||matches!(h.route,Route::Channel(id) if peer.channel!=id||self.state.me().is_none_or(|m|m.channel!=id)){continue;}
                        let now=Instant::now();self.state.speakers.insert(h.sender,now);
                        return Ok(Event::Voice(h,data.to_vec(),now));
                    }
                    _=c.out.closed()=>return Ok(c.closed())
                }
            },
        }
    }
    pub fn transfers(&self) -> crate::files::Transfers {
        match &self.backend {
            Backend::Caber(c) => crate::files::Transfers(Some(c.conn.clone())),
            Backend::TeamSpeak(_) => crate::files::Transfers(None),
        }
    }
    /// Let the server release the UID before the caller tears down Tokio.
    pub async fn shutdown(self) {
        match self.backend {
            Backend::Caber(c) => {
                let _ = timeout(Duration::from_secs(2), async {
                    if c.out.send(C::Disconnect).await.is_ok() {
                        c.conn.closed().await;
                    }
                })
                .await;
            }
            Backend::TeamSpeak(ts) => ts.shutdown().await,
        }
    }
}
