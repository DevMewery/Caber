use crate::{
    profile::Bookmark,
    session::{Event, NetStats, Refused, State},
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use caber_proto::{
    identity::Uid,
    packets::{
        Ban, BanTarget, Channel, Chat, ClientPacket as C, ConnectionInfo, Group, Lifetime, Member,
        PasswordChange, Profile, Scope, ServerPacket as S, Status,
    },
    paths::Paths,
    permissions::Permissions,
    voice::{Route, VoiceHeader},
};
use futures_util::StreamExt;
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::time::timeout;
use tsclientlib::{
    ChannelId, ChannelType, ClientId, Codec, Connection, DisconnectOptions, Identity as TsIdentity,
    InMessage, MaxClients, MessageTarget, OutCommandExt, PacketStat, Reason, ServerGroupId,
    StreamItem, TextMessageTargetMode, Version,
    data::{self, ChannelOptions},
    messages::c2s,
    prelude::*,
};
use tsproto_packets::packets::{AudioData, CodecType, OutAudio};

const TS3_MAX_OPUS_BYTES: usize = 480;

pub(crate) struct TeamSpeakBackend {
    con: Connection,
    queue: VecDeque<Event>,
    sender_names: BTreeMap<u32, String>,
    rx_seq: BTreeMap<u16, (u16, u32)>,
    tx_id: u16,
    connected_at: Instant,
    identity_path: Option<PathBuf>,
    last_counter: u64,
}

fn strip_ts_scheme(input: &str) -> &str {
    let s = input.trim();
    match s.split_once("://") {
        Some((scheme, rest))
            if scheme.eq_ignore_ascii_case("ts3") || scheme.eq_ignore_ascii_case("ts3server") =>
        {
            rest.trim_end_matches('/')
        }
        _ => s,
    }
}

pub fn has_ts_scheme(input: &str) -> bool {
    let s = input.trim().to_ascii_lowercase();
    s.starts_with("ts3://") || s.starts_with("ts3server://")
}

pub fn looks_like_ts_address(input: &str) -> bool {
    let s = input.trim().to_ascii_lowercase();
    if s.starts_with("ts3://") || s.starts_with("ts3server://") {
        return true;
    }
    let host = s.split(':').next().unwrap_or("");
    host.starts_with("ts3.")
        || host.contains(".ts3.")
        || host.ends_with(".ts3")
        || host.starts_with("teamspeak.")
        || host.contains(".teamspeak.")
}

async fn resolve_ts_candidates(raw_addr: &str) -> Vec<std::net::SocketAddr> {
    let mut addrs = Vec::new();
    // 1. Explicit IP:port
    if let Ok(sa) = raw_addr.parse::<std::net::SocketAddr>() {
        addrs.push(sa);
        return addrs;
    }
    // 2. Explicit host:port (skip SRV/TSDNS)
    if let Some((host, port_str)) = raw_addr.rsplit_once(':') {
        if !host.is_empty() && !host.contains(']') && port_str.parse::<u16>().is_ok() {
            if let Ok(Ok(found)) =
                timeout(Duration::from_secs(4), tokio::net::lookup_host(raw_addr)).await
            {
                addrs.extend(found.take(4));
            }
            return addrs;
        }
    }
    // 3. TeamSpeak SRV / TSDNS resolver with a strict per-step timeout so a
    // firewalled TSDNS server on TCP/41144 never blocks for 60+ seconds.
    let stream = tsclientlib::resolver::resolve(raw_addr.to_owned());
    futures_util::pin_mut!(stream);
    for _ in 0..4 {
        match timeout(Duration::from_secs(4), stream.next()).await {
            Ok(Some(Ok(sa))) => {
                if !addrs.contains(&sa) {
                    addrs.push(sa);
                }
            }
            Ok(Some(Err(_))) => continue,
            Ok(None) | Err(_) => break,
        }
    }
    // 4. Fallback to direct A/AAAA on default TS3 port 9987.
    if addrs.is_empty() {
        let fallback = format!("{raw_addr}:9987");
        if let Ok(Ok(found)) =
            timeout(Duration::from_secs(4), tokio::net::lookup_host(&fallback)).await
        {
            for sa in found.take(4) {
                if !addrs.contains(&sa) {
                    addrs.push(sa);
                }
            }
        }
    }
    addrs
}

fn load_or_create_ts_identity() -> (TsIdentity, Option<PathBuf>) {
    let path = Paths::discover().ok().map(|p| {
        let _ = p.create();
        p.config.join("ts3.identity")
    });
    if let Some(ref file) = path {
        if let Ok(raw) = fs::read_to_string(file) {
            if let Ok(id) = TsIdentity::new_from_str(raw.trim()) {
                return (id, path);
            }
        }
    }
    let id = TsIdentity::create();
    if let Some(ref file) = path {
        let _ = save_ts_identity(file, &id);
    }
    (id, path)
}

fn save_ts_identity(path: &Path, id: &TsIdentity) -> Result<()> {
    let serialized = format!("{}V{}\n", id.counter(), id.key().to_ts());
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = temp
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o600));
    }
    temp.write_all(serialized.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}

fn ts_uid(client: &data::Client) -> Uid {
    if let Some(ref u) = client.uid {
        Uid(*blake3::hash(&u.0).as_bytes())
    } else {
        let mut h = blake3::Hasher::new();
        h.update(b"ts3-client-");
        h.update(&client.database_id.0.to_le_bytes());
        h.update(&client.id.0.to_le_bytes());
        Uid(*h.finalize().as_bytes())
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn channel_orders(channels: &HashMap<ChannelId, data::Channel>) -> HashMap<ChannelId, i32> {
    let mut by_parent: HashMap<ChannelId, Vec<&data::Channel>> = HashMap::new();
    for ch in channels.values() {
        by_parent.entry(ch.parent).or_default().push(ch);
    }
    let mut result = HashMap::with_capacity(channels.len());
    for siblings in by_parent.values() {
        let mut after: HashMap<ChannelId, Vec<ChannelId>> = HashMap::new();
        for ch in siblings {
            after.entry(ch.order).or_default().push(ch.id);
        }
        for v in after.values_mut() {
            v.sort_by_key(|id| id.0);
        }
        let mut ordered = Vec::with_capacity(siblings.len());
        let mut seen = HashSet::new();
        let mut stack = vec![ChannelId(0)];
        while let Some(prev) = stack.pop() {
            if let Some(nexts) = after.get(&prev) {
                for &id in nexts.iter().rev() {
                    if seen.insert(id) {
                        ordered.push(id);
                        stack.push(id);
                    }
                }
            }
        }
        let mut leftover: Vec<ChannelId> = siblings
            .iter()
            .map(|c| c.id)
            .filter(|id| !seen.contains(id))
            .collect();
        leftover.sort_by_key(|id| id.0);
        ordered.extend(leftover);
        for (idx, id) in ordered.into_iter().enumerate() {
            result.insert(id, idx as i32);
        }
    }
    result
}

fn convert_channel(ch: &data::Channel, order: i32) -> Channel {
    let id = ch.id.0.min(u32::MAX as u64) as u32;
    let parent = (ch.parent.0 != 0).then(|| ch.parent.0.min(u32::MAX as u64) as u32);
    let lifetime = match ch.channel_type {
        ChannelType::Permanent => Lifetime::Permanent,
        ChannelType::SemiPermanent => Lifetime::SemiPermanent,
        ChannelType::Temporary => Lifetime::Temporary,
    };
    let profile = match ch.codec {
        Codec::OpusMusic => Profile::Music,
        _ => Profile::Voice,
    };
    let quality = u16::from(ch.codec_quality.unwrap_or(6));
    let bitrate_kbps = (16 + quality * 8).clamp(16, 128);
    let slots = match ch.max_clients {
        Some(MaxClients::Limited(n)) if n > 0 => Some(n),
        _ => None,
    };
    Channel {
        id,
        parent,
        name: ch.name.clone(),
        topic: ch.topic.clone().unwrap_or_default(),
        order,
        lifetime,
        locked: ch.has_password.unwrap_or(false),
        slots,
        profile,
        bitrate_kbps,
        thresholds: Permissions::default(),
    }
}

fn convert_member(cl: &data::Client) -> Member {
    let mut groups: Vec<u32> = cl
        .server_groups
        .iter()
        .map(|g| g.0.min(u32::MAX as u64) as u32)
        .collect();
    groups.sort_unstable();
    Member {
        session: u32::from(cl.id.0),
        uid: ts_uid(cl),
        nick: cl.name.clone(),
        channel: cl.channel.0.min(u32::MAX as u64) as u32,
        groups,
        status: Status {
            muted: cl.input_muted || !cl.input_hardware_enabled,
            deafened: cl.output_muted || !cl.output_hardware_enabled,
            away: cl.away_message.is_some(),
        },
        talk_granted: cl.talk_power_granted,
    }
}

fn convert_group(g: &data::ServerGroup) -> Group {
    Group {
        id: g.id.0.min(u32::MAX as u64) as u32,
        name: g.name.clone(),
        scope: Scope::Server,
        permissions: Permissions::default(),
        icon: None,
    }
}

fn sync_state(con: &data::Connection, state: &mut State, mut out: Option<&mut VecDeque<Event>>) {
    state.session = u32::from(con.own_client.0);
    state.name = con.server.name.clone();
    state.message = con.server.welcome_message.clone();
    state.slots = con.server.max_clients;

    let orders = channel_orders(&con.channels);
    let mut next_channels = BTreeMap::new();
    for ch in con.channels.values() {
        let converted = convert_channel(ch, orders.get(&ch.id).copied().unwrap_or(0));
        next_channels.insert(converted.id, converted);
    }
    let mut next_groups = BTreeMap::new();
    for g in con.server_groups.values() {
        let converted = convert_group(g);
        next_groups.insert(converted.id, converted);
    }
    let mut next_members = BTreeMap::new();
    for cl in con.clients.values() {
        let converted = convert_member(cl);
        next_members.insert(converted.session, converted);
    }

    if let Some(ref mut q) = out {
        for (&id, ch) in &next_channels {
            if state.channels.get(&id) != Some(ch) {
                q.push_back(Event::Packet(S::ChannelUpdated(ch.clone())));
            }
        }
        for &id in state.channels.keys() {
            if !next_channels.contains_key(&id) {
                q.push_back(Event::Packet(S::ChannelRemoved(id)));
            }
        }
        for (&id, g) in &next_groups {
            if state.groups.get(&id) != Some(g) {
                q.push_back(Event::Packet(S::GroupUpdated(g.clone())));
            }
        }
        for &id in state.groups.keys() {
            if !next_groups.contains_key(&id) {
                q.push_back(Event::Packet(S::GroupRemoved(id)));
            }
        }
        for (&id, m) in &next_members {
            if state.members.get(&id) != Some(m) {
                q.push_back(Event::Packet(S::MemberUpdated(m.clone())));
            }
        }
        for &id in state.members.keys() {
            if !next_members.contains_key(&id) {
                q.push_back(Event::Packet(S::MemberRemoved(id)));
            }
        }
    }

    state.channels = next_channels;
    state.groups = next_groups;
    state.members = next_members;
    state
        .speakers
        .retain(|id, _| state.members.contains_key(id));
}

fn codec_quality(kbps: u16) -> u8 {
    (kbps.saturating_sub(16) / 8).min(10) as u8
}

// Caber uses an index, but TeamSpeak needs the preceding sibling's ID.
fn predecessor(state: &State, channel: &Channel) -> ChannelId {
    let mut siblings: Vec<_> = state
        .channels
        .values()
        .filter(|other| other.parent == channel.parent && other.id != channel.id)
        .collect();
    siblings.sort_by_key(|ch| (ch.order, ch.id));
    let index = (channel.order.max(0) as usize).min(siblings.len());
    ChannelId(siblings[..index].last().map_or(0, |ch| ch.id.into()))
}

fn chat_target(own: ClientId, room: u32, sender: ClientId, target: MessageTarget) -> Option<Chat> {
    Some(match target {
        MessageTarget::Server => Chat::Server,
        MessageTarget::Channel => Chat::Channel(room),
        MessageTarget::Client(peer) => {
            Chat::Private(u32::from(if sender == own { peer } else { sender }.0))
        }
        MessageTarget::Poke(_) => return None,
    })
}

// tsclientlib consumes notifytextmessage and notifyclientpoke in its bookkeeper.
fn collect_book_messages(
    book: &data::Connection,
    events: Vec<tsclientlib::events::Event>,
    queue: &mut VecDeque<Event>,
    sender_names: &mut BTreeMap<u32, String>,
) {
    let room = book
        .clients
        .get(&book.own_client)
        .map_or(0, |c| c.channel.0.min(u32::MAX as u64) as u32);
    for event in events {
        if let tsclientlib::events::Event::Message {
            target,
            invoker,
            message,
        } = event
        {
            let sender = u32::from(invoker.id.0);
            if !invoker.name.trim().is_empty() {
                sender_names.insert(sender, invoker.name);
            }
            let packet = match chat_target(book.own_client, room, invoker.id, target) {
                Some(chat) => S::Message {
                    sender,
                    chat,
                    text: message,
                    unix_ms: now_unix_ms(),
                },
                None => S::Poke(sender, message),
            };
            queue.push_back(Event::Packet(packet));
        }
    }
}

fn check_voice_route(route: Route, room: u32) -> Result<()> {
    ensure!(
        route == Route::Channel(room),
        "TeamSpeak voice requires the current channel"
    );
    Ok(())
}

impl TeamSpeakBackend {
    pub(crate) async fn connect(
        server: &Bookmark,
        password: Option<String>,
    ) -> Result<(Self, State)> {
        let raw_addr = strip_ts_scheme(&server.address);
        ensure!(!raw_addr.is_empty(), "Empty TeamSpeak server address");
        ensure!(!server.nick.trim().is_empty(), "Empty nickname");

        let (ts_id, identity_path) = load_or_create_ts_identity();
        let mut last_counter = ts_id.counter();
        let version = if cfg!(windows) {
            Version::Windows_3_X_X__1
        } else {
            Version::Linux_3_X_X
        };
        let candidates = resolve_ts_candidates(raw_addr).await;
        let target: tsclientlib::ServerAddress = if let Some(&first) = candidates.first() {
            first.into()
        } else {
            raw_addr.to_owned().into()
        };
        let mut opts = Connection::build(target)
            .name(server.nick.clone())
            .identity(ts_id)
            .version(version);
        if let Some(pwd) = password.filter(|p| !p.is_empty()) {
            opts = opts.password(pwd);
        }
        let mut con = opts.connect().map_err(|e| anyhow!("TeamSpeak: {e}"))?;

        let mut initial_queue = VecDeque::new();
        let mut sender_names = BTreeMap::new();
        let mut subscribed = false;
        let deadline = Instant::now() + Duration::from_secs(25);
        loop {
            let remaining = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(15));
            ensure!(
                !remaining.is_zero(),
                "TeamSpeak connection to {} timed out waiting for client list",
                raw_addr
            );
            let item = timeout(remaining, con.events().next())
                .await
                .map_err(|_| {
                    anyhow!(
                        "TeamSpeak connection to {} timed out (check address/port or TSDNS)",
                        raw_addr
                    )
                })?
                .context("TeamSpeak connection closed during handshake")?;
            match item {
                Ok(StreamItem::BookEvents(events)) => {
                    if let Ok(book) = con.get_state() {
                        collect_book_messages(book, events, &mut initial_queue, &mut sender_names);
                    }
                    let ready = con.get_state().ok().map(|ts_state| {
                        let need_sub = !subscribed;
                        let has_me = ts_state.clients.contains_key(&ts_state.own_client);
                        (need_sub, has_me)
                    });
                    if let Some((need_sub, has_me)) = ready {
                        if need_sub {
                            subscribed = true;
                            if let Ok(ts_state) = con.get_state() {
                                let _ = ts_state.server.set_subscribed(true).send(&mut con);
                            }
                        }
                        if has_me {
                            break;
                        }
                    }
                }
                Ok(StreamItem::IdentityLevelIncreasing(lvl)) => {
                    initial_queue.push_back(Event::Packet(S::Log(format!(
                        "Increasing TeamSpeak identity security level to {lvl}…"
                    ))));
                }
                Ok(StreamItem::IdentityLevelIncreased) => {
                    if let (Some(path), Some(id)) =
                        (&identity_path, con.get_options().get_identity())
                    {
                        if id.counter() != last_counter {
                            last_counter = id.counter();
                            let _ = save_ts_identity(path, id);
                        }
                    }
                }
                Ok(StreamItem::MessageEvent(InMessage::TextMessage(msg))) => {
                    Self::collect_text(&con, &msg, &mut initial_queue, &mut sender_names);
                }
                Ok(_) => {}
                Err(e @ tsclientlib::Error::ConnectTs(_)) => {
                    return Err(Refused(format!("TeamSpeak refused: {e}")).into());
                }
                Err(e) => return Err(anyhow!("TeamSpeak connect failed: {e}")),
            }
        }

        if !subscribed {
            if let Ok(ts_state) = con.get_state() {
                let _ = ts_state.server.set_subscribed(true).send(&mut con);
            }
        }

        let mut state = State::default();
        if let Ok(ts_state) = con.get_state() {
            sync_state(ts_state, &mut state, None);
        }
        ensure!(
            state.me().is_some(),
            "TeamSpeak session missing local client"
        );
        if !state.message.trim().is_empty() {
            let server_label = if state.name.trim().is_empty() {
                "Server".to_owned()
            } else {
                state.name.clone()
            };
            sender_names.entry(0).or_insert(server_label);
            initial_queue.push_front(Event::Packet(S::Message {
                sender: 0,
                chat: Chat::Server,
                text: state.message.clone(),
                unix_ms: now_unix_ms(),
            }));
        }
        state.sender_names.extend(sender_names.clone());

        Ok((
            Self {
                con,
                queue: initial_queue,
                sender_names,
                rx_seq: BTreeMap::new(),
                tx_id: 0,
                connected_at: Instant::now(),
                identity_path,
                last_counter,
            },
            state,
        ))
    }

    fn collect_text(
        con: &Connection,
        msg: &tsclientlib::messages::s2c::InTextMessage,
        queue: &mut VecDeque<Event>,
        sender_names: &mut BTreeMap<u32, String>,
    ) {
        let own_channel = con
            .get_state()
            .ok()
            .and_then(|s| s.clients.get(&s.own_client))
            .map_or(0, |c| c.channel.0.min(u32::MAX as u64) as u32);
        let own_id = con
            .get_state()
            .ok()
            .map_or(0, |s| u32::from(s.own_client.0));
        for part in msg.iter() {
            let sender = u32::from(part.invoker_id.0);
            if !part.invoker_name.trim().is_empty() {
                sender_names.insert(sender, part.invoker_name.clone());
            }
            let chat = match part.target {
                TextMessageTargetMode::Server => Chat::Server,
                TextMessageTargetMode::Channel => Chat::Channel(own_channel),
                TextMessageTargetMode::Client => {
                    let target = part.target_client_id.map_or(sender, |id| u32::from(id.0));
                    let peer = if sender == own_id { target } else { sender };
                    Chat::Private(peer)
                }
                TextMessageTargetMode::Unknown => Chat::Server,
            };
            let unix_ms = part
                .timestamp
                .map(|t| (t.unix_timestamp_nanos() / 1_000_000) as u64)
                .unwrap_or_else(now_unix_ms);
            queue.push_back(Event::Packet(S::Message {
                sender,
                chat,
                text: part.message.clone(),
                unix_ms,
            }));
        }
    }

    fn next_rx_seq(&mut self, from: u16, id: u16) -> u32 {
        let entry = self.rx_seq.entry(from).or_insert((id, 0));
        let diff = id.wrapping_sub(entry.0);
        if diff < 0x8000 {
            if id < entry.0 {
                entry.1 = entry.1.wrapping_add(0x1_0000);
            }
            entry.0 = id;
            entry.1.wrapping_add(u32::from(id))
        } else {
            // Reordered packet from just before a wrap boundary.
            if id > entry.0 {
                entry.1.wrapping_sub(0x1_0000).wrapping_add(u32::from(id))
            } else {
                entry.1.wrapping_add(u32::from(id))
            }
        }
    }

    pub(crate) fn command(&mut self, state: &mut State, packet: C) -> Result<()> {
        let ts_state = self
            .con
            .get_state()
            .map_err(|e| anyhow!("TeamSpeak state unavailable: {e}"))?;
        let own = ts_state.own_client;
        match packet {
            C::Join { channel, password } => {
                let mut cmd = ts_state
                    .clients
                    .get(&own)
                    .context("Not in client list")?
                    .client_move(ChannelId(u64::from(channel)));
                if let Some(password) = &password {
                    cmd = cmd.set_password(password);
                }
                cmd.to_packet()
                    .send_with_result(&mut self.con)
                    .map_err(|e| anyhow!("TeamSpeak join channel failed: {e}"))?;
            }
            C::SetStatus(s) => {
                let mut upd = ts_state
                    .client_update()
                    .set_input_muted(s.muted || s.away)
                    .set_output_muted(s.deafened);
                if s.away {
                    upd = upd.set_away(Some("Away"));
                } else {
                    upd = upd.set_away(None);
                }
                upd.send_with_result(&mut self.con)
                    .map_err(|e| anyhow!("TeamSpeak status update failed: {e}"))?;
            }
            C::Rename(nick) => {
                ts_state
                    .client_update()
                    .set_name(&nick)
                    .send_with_result(&mut self.con)
                    .map_err(|e| anyhow!("TeamSpeak rename failed: {e}"))?;
            }
            C::Message(chat, text) => {
                let (target, target_client_id) = match chat {
                    Chat::Server => (TextMessageTargetMode::Server, Some(ClientId(0))),
                    Chat::Channel(room) => {
                        ensure!(
                            state.me().is_some_and(|m| m.channel == room),
                            "Different channel"
                        );
                        (
                            TextMessageTargetMode::Channel,
                            Some(ClientId(u16::try_from(room).unwrap_or(0))),
                        )
                    }
                    Chat::Private(peer) => (
                        TextMessageTargetMode::Client,
                        Some(ClientId(peer.try_into()?)),
                    ),
                };
                c2s::OutSendTextMessagePart {
                    target,
                    target_client_id,
                    message: Cow::Borrowed(&text),
                }
                .to_packet()
                .send_with_result(&mut self.con)
                .map_err(|e| anyhow!("TeamSpeak send message failed: {e}"))?;
            }
            C::Poke(target, text) => {
                let cl = ts_state
                    .clients
                    .get(&ClientId(target.try_into()?))
                    .context("Target client not found")?;
                cl.poke(&text)
                    .send_with_result(&mut self.con)
                    .map_err(|e| anyhow!("TeamSpeak poke failed: {e}"))?;
            }
            C::Move(target, channel) => {
                let cmd = c2s::OutClientMovePart {
                    client_id: ClientId(target.try_into()?),
                    channel_id: ChannelId(u64::from(channel)),
                    channel_password: None,
                }
                .to_packet();
                cmd.send_with_result(&mut self.con)
                    .map_err(|e| anyhow!("TeamSpeak move failed: {e}"))?;
            }
            C::Kick {
                session,
                scope,
                reason,
            } => {
                let cmd = c2s::OutClientKickPart {
                    client_id: ClientId(session.try_into()?),
                    reason: match scope {
                        Scope::Server => Reason::KickServer,
                        Scope::Channel(_) => Reason::KickChannel,
                    },
                    reason_message: (!reason.is_empty()).then_some(Cow::Owned(reason)),
                }
                .to_packet();
                cmd.send_with_result(&mut self.con)
                    .map_err(|e| anyhow!("TeamSpeak kick failed: {e}"))?;
            }
            C::Ban(ban) => {
                let time = ban
                    .expires_unix_s
                    .map(|expiry| {
                        let seconds = expiry.saturating_sub(now_unix_ms() / 1000);
                        ensure!(
                            seconds > 0 && seconds <= i32::MAX as u64,
                            "Invalid ban duration"
                        );
                        Ok::<_, anyhow::Error>(time::Duration::seconds(seconds as i64))
                    })
                    .transpose()?;
                if let BanTarget::Ip(ip) = ban.target {
                    c2s::OutBanAddPart {
                        ip: Some(ip),
                        name: None,
                        uid: None,
                        time,
                        ban_reason: Some(Cow::Owned(ban.reason)),
                    }
                    .to_packet()
                    .send_with_result(&mut self.con)?;
                    return Ok(());
                }
                ensure!(
                    !matches!(ban.target, BanTarget::Both(..)),
                    "Set separate IP and client bans on TeamSpeak"
                );
                let target_id = match ban.target {
                    BanTarget::User(uid) | BanTarget::Both(uid, _) => state
                        .members
                        .values()
                        .find(|m| m.uid == uid)
                        .map(|m| ClientId(m.session as u16)),
                    BanTarget::Ip(_) => None,
                };
                let client_id =
                    target_id.context("TeamSpeak ban requires an online client target")?;
                let cmd = c2s::OutBanClientPart {
                    client_id,
                    time,
                    ban_reason: (!ban.reason.is_empty()).then_some(Cow::Owned(ban.reason)),
                }
                .to_packet();
                cmd.send_with_result(&mut self.con)
                    .map_err(|e| anyhow!("TeamSpeak ban failed: {e}"))?;
            }
            C::ListBans => {
                c2s::OutBanListRequestMessage::new().send_with_result(&mut self.con)?;
                state.bans.clear();
            }
            C::Unban(id) => {
                c2s::OutBanDelPart {
                    ban_id: id.try_into()?,
                }
                .to_packet()
                .send_with_result(&mut self.con)?;
                c2s::OutBanListRequestMessage::new().send_with_result(&mut self.con)?;
                state.bans.clear();
            }
            C::Subscribe(id, enabled) => {
                ts_state
                    .channels
                    .get(&ChannelId(id.into()))
                    .context("Unknown channel")?
                    .set_subscribed(enabled)
                    .send_with_result(&mut self.con)?;
            }
            C::GrantTalk(id, enabled) => {
                c2s::OutClientEditPart {
                    client_id: ClientId(id.try_into()?),
                    description: None,
                    talk_power_granted: Some(enabled),
                }
                .to_packet()
                .send_with_result(&mut self.con)?;
            }
            C::SetMembership {
                uid,
                group,
                enabled,
            } => {
                let client = ts_state
                    .clients
                    .values()
                    .find(|c| ts_uid(c) == uid)
                    .context("Select an online TeamSpeak user")?;
                let group = ServerGroupId(group.into());
                ensure!(
                    ts_state.server_groups.contains_key(&group),
                    "Unknown server group"
                );
                let command = if enabled {
                    client.add_server_group(group)
                } else {
                    client.remove_server_group(group)
                };
                command.send_with_result(&mut self.con)?;
            }
            C::SaveGroup(group) => {
                ensure!(
                    group.scope == Scope::Server
                        && group.icon.is_none()
                        && group.permissions == Permissions::default(),
                    "TeamSpeak group powers and icons must be managed in TeamSpeak"
                );
                let server_group_id = ServerGroupId(group.id.into());
                let name = Cow::Owned(group.name);
                let command = if ts_state.server_groups.contains_key(&server_group_id) {
                    c2s::OutServerGroupRenamePart {
                        server_group_id,
                        name,
                    }
                    .to_packet()
                } else {
                    c2s::OutServerGroupAddPart {
                        name,
                        group_type: None,
                    }
                    .to_packet()
                };
                command.send_with_result(&mut self.con)?;
            }
            C::DeleteGroup(id) => {
                c2s::OutServerGroupDelPart {
                    server_group_id: ServerGroupId(id.into()),
                    force: false,
                }
                .to_packet()
                .send_with_result(&mut self.con)?;
            }
            C::UsePrivilegeKey(token) => {
                let cmd = c2s::OutTokenUsePart {
                    token: Cow::Owned(token),
                }
                .to_packet();
                cmd.send_with_result(&mut self.con)
                    .map_err(|e| anyhow!("TeamSpeak privilege key failed: {e}"))?;
            }
            C::DeleteChannel(id) => {
                let cmd = c2s::OutChannelDeletePart {
                    channel_id: ChannelId(u64::from(id)),
                    force: false,
                }
                .to_packet();
                cmd.send_with_result(&mut self.con)
                    .map_err(|e| anyhow!("TeamSpeak delete channel failed: {e}"))?;
            }
            C::SaveChannel {
                create: true,
                channel: c,
                password,
            } => {
                ensure!(
                    c.thresholds == Permissions::default(),
                    "TeamSpeak uses separate channel permissions"
                );
                let mut opts = ChannelOptions::new(&c.name)
                    .codec_quality(codec_quality(c.bitrate_kbps))
                    .order(predecessor(state, &c));
                if let PasswordChange::Set(ref pwd) = password {
                    opts = opts.password(pwd);
                }
                if let Some(parent) = c.parent {
                    opts = opts.parent_id(ChannelId(u64::from(parent)));
                }
                if !c.topic.is_empty() {
                    opts = opts.topic(&c.topic);
                }
                opts = opts.channel_type(match c.lifetime {
                    Lifetime::Permanent => ChannelType::Permanent,
                    Lifetime::SemiPermanent => ChannelType::SemiPermanent,
                    Lifetime::Temporary => ChannelType::Temporary,
                });
                opts = opts.codec(match c.profile {
                    Profile::Music => Codec::OpusMusic,
                    Profile::Voice => Codec::OpusVoice,
                });
                if let Some(n) = c.slots {
                    opts = opts.max_clients(MaxClients::Limited(n));
                }
                ts_state
                    .server
                    .add_channel(opts)
                    .send_with_result(&mut self.con)
                    .map_err(|e| anyhow!("TeamSpeak create channel failed: {e}"))?;
            }
            C::SaveChannel {
                create: false,
                channel: c,
                password,
            } => {
                let old = state.channels.get(&c.id).context("Unknown channel")?;
                ensure!(
                    old.thresholds == c.thresholds,
                    "TeamSpeak uses separate channel permissions"
                );
                let ch = ts_state
                    .channels
                    .get(&ChannelId(c.id.into()))
                    .context("Unknown channel")?;
                let mut edit = ch.edit();
                if c.name != old.name {
                    edit.name = Some(Cow::Borrowed(&c.name));
                }
                if c.topic != old.topic {
                    edit.topic = Some(Cow::Borrowed(&c.topic));
                }
                if c.lifetime != old.lifetime {
                    edit = edit.set_channel_type(match c.lifetime {
                        Lifetime::Permanent => ChannelType::Permanent,
                        Lifetime::SemiPermanent => ChannelType::SemiPermanent,
                        Lifetime::Temporary => ChannelType::Temporary,
                    });
                }
                if c.slots != old.slots {
                    edit = edit.set_max_clients(
                        c.slots.map_or(MaxClients::Unlimited, MaxClients::Limited),
                    );
                }
                if c.profile != old.profile {
                    edit.codec = Some(if c.profile == Profile::Voice {
                        Codec::OpusVoice
                    } else {
                        Codec::OpusMusic
                    });
                }
                if c.bitrate_kbps != old.bitrate_kbps {
                    edit.codec_quality = Some(codec_quality(c.bitrate_kbps));
                }
                match &password {
                    PasswordChange::Set(p) => edit = edit.set_password(Some(p)),
                    PasswordChange::Remove => edit = edit.set_password(None),
                    PasswordChange::Keep => {}
                }
                let moving = old.parent != c.parent || old.order != c.order;
                let move_cmd = moving.then(|| {
                    ch.channel_move(
                        ChannelId(c.parent.unwrap_or(0).into()),
                        predecessor(state, &c),
                    )
                });
                if c.name != old.name
                    || c.topic != old.topic
                    || c.lifetime != old.lifetime
                    || c.slots != old.slots
                    || c.profile != old.profile
                    || c.bitrate_kbps != old.bitrate_kbps
                    || password != PasswordChange::Keep
                {
                    edit.to_packet().send_with_result(&mut self.con)?;
                }
                if let Some(cmd) = move_cmd {
                    cmd.send_with_result(&mut self.con)?;
                }
            }
            C::Inspect(target) => {
                let member = state.members.get(&target).cloned();
                let stats = self.stats();
                let (uid, os) =
                    if let Some(cl) = ts_state.clients.get(&ClientId(target.try_into()?)) {
                        (
                            ts_uid(cl),
                            cl.optional_data
                                .as_ref()
                                .map_or_else(|| "TeamSpeak 3".into(), |d| d.platform.clone()),
                        )
                    } else if let Some(m) = member {
                        (m.uid, "TeamSpeak 3".into())
                    } else {
                        bail!("Client not found");
                    };
                self.queue.push_back(Event::Packet(S::Info(ConnectionInfo {
                    session: target,
                    uid,
                    os,
                    uptime_s: self.connected_at.elapsed().as_secs(),
                    ping_us: stats.rtt.as_micros().min(u128::from(u32::MAX)) as u32,
                    jitter_us: 0,
                    loss_basis_points: 0,
                    bitrate_bps: u32::from(state.room().map_or(64, |r| r.bitrate_kbps)) * 1000,
                })));
            }
            C::Ping(n) => {
                self.queue.push_back(Event::Packet(S::Pong(n)));
            }
            _ => {
                self.queue.push_back(Event::Packet(S::Log(
                    "This action is not supported on TeamSpeak 3 servers".into(),
                )));
            }
        }
        Ok(())
    }

    pub(crate) fn stats(&self) -> NetStats {
        let Ok(st) = self.con.get_network_stats() else {
            return NetStats::default();
        };
        let rx_bytes = st.total_bytes[PacketStat::InControl as usize]
            + st.total_bytes[PacketStat::InKeepalive as usize]
            + st.total_bytes[PacketStat::InSpeech as usize];
        let tx_bytes = st.total_bytes[PacketStat::OutControl as usize]
            + st.total_bytes[PacketStat::OutKeepalive as usize]
            + st.total_bytes[PacketStat::OutSpeech as usize];
        let sent_packets = st.total_packets[PacketStat::OutControl as usize]
            + st.total_packets[PacketStat::OutKeepalive as usize]
            + st.total_packets[PacketStat::OutSpeech as usize];
        NetStats {
            rtt: st.rtt,
            lost_packets: 0,
            sent_packets,
            rx_bytes,
            tx_bytes,
        }
    }

    pub(crate) fn mtu(&self) -> usize {
        TS3_MAX_OPUS_BYTES
    }

    pub(crate) fn transmit(
        &mut self,
        state: &mut State,
        route: Route,
        payload: &[u8],
    ) -> Result<()> {
        ensure!(
            (1..=self.mtu()).contains(&payload.len()),
            "Invalid Opus frame size"
        );
        let me = state.me().context("Missing local session")?;
        ensure!(
            !me.status.muted && !me.status.deafened && !me.status.away,
            "Transmission is disabled"
        );
        check_voice_route(route, me.channel)?;
        if !self.con.can_send_audio() {
            return Ok(());
        }
        let codec = match state.room().map(|r| &r.profile) {
            Some(Profile::Music) => CodecType::OpusMusic,
            _ => CodecType::OpusVoice,
        };
        let packet = OutAudio::new(&AudioData::C2S {
            id: self.tx_id,
            codec,
            data: payload,
        });
        self.con
            .send_audio(packet)
            .context("TeamSpeak audio send failed")?;
        self.tx_id = self.tx_id.wrapping_add(1);
        state.speakers.insert(state.session, Instant::now());
        Ok(())
    }

    pub(crate) async fn next(&mut self, state: &mut State) -> Result<Event> {
        loop {
            if let Some(mut ev) = self.queue.pop_front() {
                if !self.sender_names.is_empty() {
                    state.sender_names.extend(self.sender_names.clone());
                }
                if let Event::Packet(ref mut p) = ev {
                    if let S::Message {
                        chat: Chat::Channel(room),
                        ..
                    } = p
                    {
                        if *room == 0 {
                            if let Some(me) = state.me() {
                                *room = me.channel;
                            }
                        }
                    }
                    if matches!(p, S::Message { .. } | S::Poke(..) | S::BanEntry(..)) {
                        state.record_message(p)?;
                    }
                }
                return Ok(ev);
            }
            let Some(item) = self.con.events().next().await else {
                return Ok(Event::Closed {
                    reason: "TeamSpeak connection closed".into(),
                    retry: false,
                });
            };
            match item {
                Ok(StreamItem::BookEvents(events)) => {
                    if let Ok(ts_state) = self.con.get_state() {
                        sync_state(ts_state, state, Some(&mut self.queue));
                        collect_book_messages(
                            ts_state,
                            events,
                            &mut self.queue,
                            &mut self.sender_names,
                        );
                    }
                }
                Ok(StreamItem::MessageEvent(InMessage::BanList(list))) => {
                    for part in list.iter().take(1024) {
                        let target = if part.uid.0.is_empty() {
                            BanTarget::Ip(part.ip)
                        } else {
                            BanTarget::User(Uid(*blake3::hash(&part.uid.0).as_bytes()))
                        };
                        let expires_unix_s = (part.duration.whole_seconds() > 0).then(|| {
                            part.created
                                .unix_timestamp()
                                .saturating_add(part.duration.whole_seconds())
                                .max(0) as u64
                        });
                        self.queue.push_back(Event::Packet(S::BanEntry(
                            part.ban_id.into(),
                            Ban {
                                target,
                                expires_unix_s,
                                reason: part.reason.clone(),
                            },
                        )));
                    }
                    self.queue.push_back(Event::Packet(S::BansEnd));
                }
                Ok(StreamItem::MessageEvent(InMessage::TextMessage(msg))) => {
                    Self::collect_text(&self.con, &msg, &mut self.queue, &mut self.sender_names);
                }
                Ok(StreamItem::MessageEvent(InMessage::ClientPoke(poke))) => {
                    for part in poke.iter() {
                        let sender = u32::from(part.invoker_id.0);
                        if !part.invoker_name.trim().is_empty() {
                            self.sender_names.insert(sender, part.invoker_name.clone());
                        }
                        self.queue
                            .push_back(Event::Packet(S::Poke(sender, part.message.clone())));
                    }
                }
                Ok(StreamItem::Audio(packet)) => {
                    let (id, from, codec, data, is_whisper) = match packet.data().data() {
                        AudioData::S2C {
                            id,
                            from,
                            codec,
                            data,
                        } => (*id, *from, *codec, *data, false),
                        AudioData::S2CWhisper {
                            id,
                            from,
                            codec,
                            data,
                        } => (*id, *from, *codec, *data, true),
                        _ => continue,
                    };
                    if data.is_empty()
                        || !matches!(codec, CodecType::OpusVoice | CodecType::OpusMusic)
                    {
                        continue;
                    }
                    let sender = u32::from(from);
                    if sender == state.session {
                        continue;
                    }
                    let seq = self.next_rx_seq(from, id);
                    let route = if is_whisper {
                        Route::Whisper(1)
                    } else {
                        let ch = state.members.get(&sender).map_or(0, |m| m.channel);
                        Route::Channel(ch)
                    };
                    let now = Instant::now();
                    state.speakers.insert(sender, now);
                    return Ok(Event::Voice(
                        VoiceHeader {
                            sender,
                            sequence: seq,
                            route,
                        },
                        data.to_vec(),
                        now,
                    ));
                }
                Ok(StreamItem::IdentityLevelIncreased) => {
                    if let (Some(path), Some(id)) =
                        (&self.identity_path, self.con.get_options().get_identity())
                    {
                        if id.counter() != self.last_counter {
                            self.last_counter = id.counter();
                            let _ = save_ts_identity(path, id);
                        }
                    }
                }
                Ok(StreamItem::DisconnectedTemporarily(reason)) => {
                    return Ok(Event::Packet(S::Log(format!(
                        "TeamSpeak temporarily disconnected ({reason:?}), reconnecting…"
                    ))));
                }
                Ok(StreamItem::MessageResult(_, Err(e))) => {
                    let msg = format!("TeamSpeak error: {e}");
                    self.queue.push_back(Event::Packet(S::Message {
                        sender: 0,
                        chat: Chat::Server,
                        text: format!("[{msg}]"),
                        unix_ms: now_unix_ms(),
                    }));
                    return Ok(Event::Packet(S::Log(msg)));
                }
                Ok(_) => {}
                Err(e) => {
                    return Ok(Event::Closed {
                        reason: format!("TeamSpeak disconnected: {e}"),
                        retry: false,
                    });
                }
            }
        }
    }

    pub(crate) async fn shutdown(mut self) {
        let _ = timeout(Duration::from_secs(2), async {
            if self.con.disconnect(DisconnectOptions::new()).is_ok() {
                while self.con.events().next().await.is_some() {}
            }
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ts_scheme_detection_and_stripping() {
        assert_eq!(strip_ts_scheme(" TS3SERVER://localhost/ "), "localhost");
        assert!(has_ts_scheme("ts3://voice.example.org:9987"));
        assert!(has_ts_scheme("ts3server://localhost"));
        assert!(!has_ts_scheme("voice.example.org:9987"));
        assert_eq!(
            strip_ts_scheme("ts3://example.org:9987/"),
            "example.org:9987"
        );
        assert_eq!(
            strip_ts_scheme("ts3server://127.0.0.1:9987"),
            "127.0.0.1:9987"
        );
    }

    #[test]
    fn book_chat_selects_peer_for_both_directions_and_separates_pokes() {
        let me = ClientId(7);
        let peer = ClientId(9);
        for (sender, recipient) in [(me, peer), (peer, me)] {
            assert_eq!(
                chat_target(me, 12, sender, MessageTarget::Client(recipient)),
                Some(Chat::Private(9))
            );
        }
        assert_eq!(
            chat_target(me, 12, peer, MessageTarget::Channel),
            Some(Chat::Channel(12))
        );
        assert_eq!(
            chat_target(me, 12, peer, MessageTarget::Server),
            Some(Chat::Server)
        );
        assert_eq!(chat_target(me, 12, peer, MessageTarget::Poke(peer)), None);
    }

    #[test]
    fn ts_voice_never_broadcasts_whispers_or_stale_channel_frames() {
        assert!(check_voice_route(Route::Channel(7), 7).is_ok());
        assert!(check_voice_route(Route::Channel(8), 7).is_err());
        assert!(check_voice_route(Route::Whisper(7), 7).is_err());
    }

    #[test]
    fn channel_move_uses_final_index_after_removing_source() {
        let mut state = State::default();
        for (order, id) in [30, 10, 20].into_iter().enumerate() {
            state.channels.insert(
                id,
                Channel {
                    id,
                    order: order as i32,
                    parent: None,
                    name: id.to_string(),
                    topic: String::new(),
                    lifetime: Lifetime::Permanent,
                    locked: false,
                    slots: None,
                    profile: Profile::Voice,
                    bitrate_kbps: 64,
                    thresholds: Permissions::default(),
                },
            );
        }
        let mut ch = state.channels[&30].clone();
        for (index, previous) in [(-1, 0), (0, 0), (1, 10), (2, 20), (99, 20)] {
            ch.order = index;
            assert_eq!(predecessor(&state, &ch), ChannelId(previous));
        }
        ch.parent = Some(10);
        assert_eq!(predecessor(&state, &ch), ChannelId(0));
    }

    #[test]
    fn ts_identity_round_trip_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("ts3.identity");
        let id = TsIdentity::create();
        save_ts_identity(&file, &id).unwrap();
        let raw = fs::read_to_string(&file).unwrap();
        let loaded = TsIdentity::new_from_str(raw.trim()).unwrap();
        assert_eq!(loaded.counter(), id.counter());
        assert_eq!(loaded.key().to_ts(), id.key().to_ts());
    }
}
