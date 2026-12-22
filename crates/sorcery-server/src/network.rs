use crate::{LOBBY, State, User, admin, commands, files, router::Router, state, storage, wire};
use anyhow::{Context, Result, ensure};
use quinn::{Connection, Endpoint, RecvStream, SendStream};
use rand_core::{OsRng, RngCore};
use rustls::pki_types::PrivatePkcs8KeyDer;
use sorcery_proto::{
    admin::AdminKey,
    identity::{TLS_EXPORTER_LABEL, Uid},
    packets::{ClientPacket as C, ServerPacket as S, *},
};
use std::{
    fs,
    net::{Ipv4Addr, SocketAddr},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    net::TcpListener,
    sync::{Mutex, Semaphore, mpsc, watch},
    task::JoinSet,
    time::timeout,
};

#[derive(Clone)]
pub(crate) struct Shared {
    pub state: Arc<Mutex<State>>,
    pub stop: watch::Sender<Option<bool>>,
    pub started: Instant,
    pub passwords: Arc<Semaphore>,
    router: Arc<Router>,
    transfers: Arc<Semaphore>,
}

impl Shared {
    pub async fn verify(&self, hash: String, plain: String) -> state::Result {
        let permit = self
            .passwords
            .clone()
            .try_acquire_owned()
            .map_err(|_| Failure::RateLimited)?;
        let valid = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            storage::verify_password(&hash, &plain)
        })
        .await
        .map_err(|_| Failure::Internal)?;
        if valid {
            Ok(())
        } else {
            Err(Failure::Authentication)
        }
    }
}

pub struct Server {
    shared: Shared,
    endpoint: Endpoint,
    listener: TcpListener,
    key: AdminKey,
    addr: SocketAddr,
    admin_addr: SocketAddr,
    discovery: tempfile::TempPath,
}

impl Server {
    pub async fn bind(root: &Path) -> Result<Self> {
        let root = root.canonicalize()?;
        let (store, catalog) = storage::Store::open(&root)?;
        let config = storage::load_config(&root)?;
        ensure!(catalog.channels.contains_key(&LOBBY), "missing lobby");
        let cert = fs::read(root.join("cert.der"))?;
        let private = PrivatePkcs8KeyDer::from(fs::read(root.join("key.der"))?);
        let key = AdminKey::new(fs::read(root.join("admin.key"))?.as_slice().try_into()?);
        let mut tls = quinn::ServerConfig::with_single_cert(vec![cert.into()], private.into())?;
        let mut transport = quinn::TransportConfig::default();
        transport
            .max_concurrent_uni_streams(0u32.into())
            .max_concurrent_bidi_streams(5u32.into())
            .stream_receive_window(131072u32.into())
            .receive_window(524288u32.into())
            .send_window(524288)
            .datagram_receive_buffer_size(Some(32768))
            .datagram_send_buffer_size(65536)
            .keep_alive_interval(Some(Duration::from_secs(8)));
        tls.transport_config(Arc::new(transport)).migration(false);
        let endpoint = wire::endpoint((config.bind, config.settings.port).into(), Some(tls))?;
        let addr = endpoint.local_addr()?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, config.admin_port)).await?;
        let admin_addr = listener.local_addr()?;
        let tmp = tempfile::NamedTempFile::new_in(&root)?;
        fs::write(tmp.path(), admin_addr.to_string())?;
        let discovery = tmp.into_temp_path();
        discovery.persist(root.join("admin.addr"))?;
        let discovery = tempfile::TempPath::try_from_path(root.join("admin.addr"))?;
        let router = Arc::new(Router::default());
        let mut state = State {
            root,
            store,
            catalog,
            config,
            users: Default::default(),
            logs: Default::default(),
            rx: 0,
            tx: 0,
            reserved: 0,
            router: router.clone(),
            next_id: 1,
        };
        state.log(format!("listening on {addr} UDP; IPC {admin_addr}"));
        let shared = Shared {
            state: Arc::new(Mutex::new(state)),
            router,
            stop: watch::channel(None).0,
            started: Instant::now(),
            passwords: Arc::new(Semaphore::new(2)),
            transfers: Arc::new(Semaphore::new(32)),
        };
        Ok(Self {
            shared,
            endpoint,
            listener,
            key,
            addr,
            admin_addr,
            discovery,
        })
    }
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }
    pub fn admin_addr(&self) -> SocketAddr {
        self.admin_addr
    }

    pub async fn run(self) -> Result<bool> {
        let Self {
            shared,
            endpoint,
            listener,
            key,
            discovery,
            ..
        } = self;
        let mut stop = shared.stop.subscribe();
        let mut clients = JoinSet::new();
        let pending = Arc::new(Semaphore::new(32));
        let admin = admin::serve(listener, shared.clone(), key);
        tokio::pin!(admin);
        let signal = termination();
        tokio::pin!(signal);
        loop {
            tokio::select! {
                _=stop.changed()=>break,
                result=&mut signal=>{result?;break;}
                result=&mut admin=>{result?;break;}
                Some(result)=clients.join_next(),if !clients.is_empty()=>{
                    if let Err(e)=result {eprintln!("session failed: {e}");}
                }
                request=endpoint.accept()=>{
                    let Some(request)=request else{break;};
                    let Ok(permit)=pending.clone().try_acquire_owned() else{request.refuse();continue;};
                    let shared=shared.clone();
                    clients.spawn(async move{
                        let Ok(Ok((conn,send,recv,id,rx,jitter)))=timeout(Duration::from_secs(12),handshake(&shared,request)).await else{return;};
                        drop(permit);
                        let mut send=send;
                        let mut recv=recv;
                        tokio::select!{
                            _=control(&shared,id,&mut recv)=>(),
                            _=writer(&mut send,rx)=>(),
                            _=voice(&shared.router,id,&conn,&jitter)=>(),
                            _=transfers(&shared,id,&conn)=>(),
                        }
                        let _=shared.state.lock().await.kick(id,"connection closed");
                    });
                }
            }
        }
        drop(discovery);
        endpoint.close(0u32.into(), b"server shutdown");
        clients.shutdown().await;
        endpoint.wait_idle().await;
        Ok(stop.borrow().unwrap_or(false))
    }
}

async fn termination() -> Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate())?;
        tokio::select! {r=tokio::signal::ctrl_c()=>r?,_=term.recv()=>()}
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await?;
    Ok(())
}

type Frames = mpsc::Receiver<bytes::Bytes>;

async fn handshake(
    shared: &Shared,
    request: quinn::Incoming,
) -> Result<(
    Connection,
    SendStream,
    RecvStream,
    u32,
    Frames,
    Arc<AtomicU32>,
)> {
    let conn = request.await?;
    let (mut send, mut recv) = conn.accept_bi().await?;
    send.set_priority(10)?;
    ensure!(
        matches!(wire::read::<C>(&mut recv).await?, C::Ping(0)),
        "invalid control preface"
    );
    let mut challenge = [0; 32];
    OsRng
        .try_fill_bytes(&mut challenge)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    wire::write(&mut send, &S::Challenge(challenge)).await?;
    let mut exporter = [0; 32];
    conn.export_keying_material(&mut exporter, TLS_EXPORTER_LABEL, b"")
        .map_err(|_| anyhow::anyhow!("TLS exporter"))?;
    let login = wire::read::<C>(&mut recv).await?;
    let auth = async {
        let C::Login {
            proof,
            password,
            nick,
            os,
        } = login
        else {
            return Err(Failure::Invalid);
        };
        let uid = proof
            .verify(&challenge, &exporter)
            .map_err(|_| Failure::Authentication)?;
        let hash = shared.state.lock().await.config.password_hash.clone();
        if let Some(h) = hash.clone() {
            shared
                .verify(h, password.ok_or(Failure::Authentication)?)
                .await?;
        }
        let mut state = shared.state.lock().await;
        if hash != state.config.password_hash {
            return Err(Failure::Authentication);
        }
        state.admit(&conn, uid, nick, os)
    }
    .await;
    match auth {
        Ok((id, rx, jitter)) => Ok((conn, send, recv, id, rx, jitter)),
        Err(reason) => {
            wire::write(&mut send, &S::Rejected(reason)).await?;
            send.finish()?;
            let _ = timeout(Duration::from_secs(1), send.stopped()).await;
            anyhow::bail!("login rejected")
        }
    }
}

impl State {
    fn admit(
        &mut self,
        conn: &Connection,
        uid: Uid,
        nick: String,
        os: String,
    ) -> state::Result<(u32, Frames, Arc<AtomicU32>)> {
        if self.catalog.banned(uid, conn.remote_address().ip()) {
            return Err(Failure::Banned);
        }
        let settings = &self.config.settings;
        if self.users.len() >= usize::from(settings.slots) {
            return Err(Failure::Full);
        }
        if self.users.values().any(|u| u.member.uid == uid) {
            return Err(Failure::Conflict);
        }
        let id = self.next_id;
        self.next_id = id.checked_add(1).ok_or(Failure::Full)?;
        let (out, rx) = mpsc::channel(3072);
        let jitter = Arc::new(AtomicU32::new(0));
        let member = Member {
            session: id,
            uid,
            nick,
            channel: LOBBY,
            groups: self.catalog.groups_for(uid),
            status: Status::default(),
            talk_granted: false,
        };
        let u = User {
            member,
            conn: conn.clone(),
            os,
            joined: Instant::now(),
            out,
            jitter: jitter.clone(),
            visible: Default::default(),
            ignored: Default::default(),
            whispers: Default::default(),
        };
        u.send(&S::Welcome {
            session: id,
            name: settings.name.clone(),
            message: settings.welcome.clone(),
            slots: settings.slots,
        });
        for ch in self.catalog.channels.values() {
            u.send(&S::ChannelUpdated(ch.clone()));
        }
        for group in self.catalog.groups.values() {
            u.send(&S::GroupUpdated(group.clone()));
        }
        self.users.insert(id, u);
        self.refresh(Some(id));
        self.users[&id].send(&S::SnapshotEnd);
        self.log(format!("joined {id} {uid}"));
        Ok((id, rx, jitter))
    }
}

async fn writer(send: &mut SendStream, mut rx: Frames) -> Result<()> {
    while let Some(frame) = rx.recv().await {
        timeout(Duration::from_secs(10), send.write_all(&frame)).await??;
    }
    Ok(())
}

struct Budget {
    start: Instant,
    left: u32,
    limit: u32,
}
impl Budget {
    fn new(limit: u32) -> Self {
        Self {
            start: Instant::now(),
            left: limit,
            limit,
        }
    }
    fn allow(&mut self) -> bool {
        if self.start.elapsed() >= Duration::from_secs(1) {
            self.start = Instant::now();
            self.left = self.limit;
        }
        if self.left == 0 {
            return false;
        }
        self.left -= 1;
        true
    }
}

async fn control(shared: &Shared, id: u32, recv: &mut RecvStream) -> Result<()> {
    let mut limit = Budget::new(40);
    loop {
        let packet = wire::read::<C>(recv).await?;
        let ping = matches!(packet, C::Ping(_));
        let result = if limit.allow() {
            commands::dispatch(shared, id, packet).await
        } else {
            Err(Failure::RateLimited)
        };
        let state = shared.state.lock().await;
        let user = state.users.get(&id).context("session removed")?;
        match result {
            Ok(()) if !ping => user.send(&S::Accepted),
            Ok(()) => (),
            Err(reason) => user.send(&S::Rejected(reason)),
        }
    }
}

async fn voice(router: &Router, id: u32, conn: &Connection, jitter: &AtomicU32) -> Result<()> {
    let mut limit = Budget::new(80);
    let mut last: Option<(u32, Instant)> = None;
    let mut estimate = 0.0f64;
    loop {
        let bytes = conn.read_datagram().await?;
        if !limit.allow() {
            continue;
        }
        if let Some(sequence) = router.route(id, bytes) {
            let now = Instant::now();
            if let Some((prev, t)) = last {
                let delta = sequence.wrapping_sub(prev);
                let elapsed = now.duration_since(t).as_micros();
                if (1..=15).contains(&delta) && elapsed < 300000 {
                    estimate +=
                        ((elapsed as f64 - 20000. * f64::from(delta)).abs() - estimate) / 16.;
                    jitter.store(estimate as u32, Ordering::Relaxed);
                }
            }
            last = Some((sequence, now));
        }
    }
}

async fn transfers(shared: &Shared, id: u32, conn: &Connection) -> Result<()> {
    let mut jobs = JoinSet::new();
    let mut limit = Budget::new(8);
    loop {
        tokio::select! {
            Some(_)=jobs.join_next(),if !jobs.is_empty()=>(),
            streams=conn.accept_bi(),if jobs.len()<4=>{
                let (send,recv)=streams?;
                if !limit.allow(){continue;}
                let Ok(permit)=shared.transfers.clone().try_acquire_owned() else{continue;};
                let shared=shared.clone();
                jobs.spawn(async move{
                    let _permit=permit;
                    files::serve(shared,id,send,recv).await
                });
            }
        }
    }
}
