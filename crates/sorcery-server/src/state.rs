use crate::{
    Catalog, GUEST, LOBBY,
    router::Router,
    storage::{Config, Store},
};
use bytes::Bytes;
use sorcery_proto::{
    codec,
    identity::Uid,
    packets::*,
    permissions::{Permission as P, Permissions},
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    net::IpAddr,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::mpsc;

pub(crate) type Result<T = ()> = std::result::Result<T, Failure>;
pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub(crate) struct User {
    pub member: Member,
    pub conn: quinn::Connection,
    pub os: String,
    pub joined: Instant,
    pub jitter: Arc<AtomicU32>,
    pub out: mpsc::Sender<Bytes>,
    pub visible: BTreeSet<u32>,
    pub ignored: BTreeSet<u32>,
    pub whispers: BTreeMap<u32, Vec<WhisperTarget>>,
}

impl User {
    pub fn send(&self, p: &ServerPacket) {
        match codec::encode(p) {
            Ok(frame) => self.queue(frame.into()),
            Err(e) => eprintln!("control serialization failed: {e}"),
        }
    }

    fn queue(&self, frame: Bytes) {
        if self.out.try_send(frame).is_err() {
            self.conn.close(3u32.into(), b"control queue full");
        }
    }

    pub fn info(&self, bitrate: u16) -> ConnectionInfo {
        let stats = self.conn.stats().path;
        ConnectionInfo {
            session: self.member.session,
            uid: self.member.uid,
            os: self.os.clone(),
            ping_us: self.conn.rtt().as_micros().min(u32::MAX as u128) as u32,
            jitter_us: self.jitter.load(Ordering::Relaxed),
            loss_basis_points: (stats.lost_packets.saturating_mul(10000)
                / stats.sent_packets.max(1))
            .min(10000) as u16,
            bitrate_bps: u32::from(bitrate) * 1000,
            uptime_s: self.joined.elapsed().as_secs(),
        }
    }
}

pub(crate) struct State {
    pub root: PathBuf,
    pub store: Store,
    pub config: Config,
    pub catalog: Catalog,
    pub users: BTreeMap<u32, User>,
    pub logs: VecDeque<(u64, String)>,
    pub rx: u64,
    pub tx: u64,
    pub reserved: u64,
    pub router: Arc<Router>,
    pub next_id: u32,
}

fn applies(b: &Ban, uid: Uid, ip: IpAddr) -> bool {
    if b.expires_unix_s.is_some_and(|t| t <= now_ms() / 1000) {
        return false;
    }
    match b.target {
        BanTarget::Ip(a) => a.to_canonical() == ip.to_canonical(),
        BanTarget::User(u) => u == uid,
        BanTarget::Both(u, a) => u == uid || a.to_canonical() == ip.to_canonical(),
    }
}

impl Catalog {
    pub fn groups_for(&self, uid: Uid) -> Vec<u32> {
        let mut ids = vec![GUEST];
        if let Some(extra) = self.memberships.get(&uid) {
            ids.extend(
                extra
                    .iter()
                    .copied()
                    .filter(|&g| g != GUEST && self.groups.contains_key(&g)),
            );
        }
        ids
    }

    pub fn powers(&self, uid: Uid, room: Option<u32>) -> Permissions {
        let ids = self.groups_for(uid);
        Permissions::aggregate(
            ids.iter()
                .filter_map(|id| self.groups.get(id))
                .filter(|g| match g.scope {
                    Scope::Server => true,
                    Scope::Channel(c) => room == Some(c),
                })
                .map(|g| &g.permissions),
        )
    }

    pub fn set_group(&mut self, uid: Uid, group: u32, enable: bool) -> Result {
        if group == GUEST && enable {
            return Ok(());
        }
        if group == GUEST || !self.groups.contains_key(&group) {
            return Err(Failure::Invalid);
        }
        let ids = self.memberships.entry(uid).or_default();
        if enable && !ids.contains(&group) {
            if ids.len() >= 255 {
                return Err(Failure::Full);
            }
            ids.push(group);
        }
        if !enable {
            ids.retain(|&id| id != group);
        }
        if ids.is_empty() {
            self.memberships.remove(&uid);
        }
        Ok(())
    }

    pub fn remove_group(&mut self, id: u32) {
        self.groups.remove(&id);
        self.keys.retain(|_, g| *g != id);
        self.memberships.retain(|_, ids| {
            ids.retain(|&g| g != id);
            !ids.is_empty()
        });
    }

    pub fn banned(&self, uid: Uid, ip: IpAddr) -> bool {
        self.bans.values().any(|b| applies(b, uid, ip))
    }
}

impl State {
    pub fn log(&mut self, msg: String) {
        let n = self.logs.back().map_or(1, |(n, _)| n + 1);
        if self.logs.len() >= 512 {
            self.logs.pop_front();
        }
        let line = format!("{} {}", now_ms(), msg);
        eprintln!("{line}");
        self.logs.push_back((n, line));
    }

    pub fn broadcast(&self, p: ServerPacket) {
        if let Ok(frame) = codec::encode(&p) {
            let data = Bytes::from(frame);
            for u in self.users.values() {
                u.queue(data.clone());
            }
        }
    }

    pub fn allowed(&self, id: u32, action: P, room: Option<u32>, target: Option<Uid>) -> bool {
        let Some(actor) = self.users.get(&id) else {
            return false;
        };
        let thresholds = match room {
            Some(c) => match self.catalog.channels.get(&c) {
                Some(ch) => Some(&ch.thresholds),
                None => return false,
            },
            None => None,
        };
        let protection = target.map(|u| self.catalog.powers(u, room));
        self.catalog
            .powers(actor.member.uid, room)
            .allows(action, thresholds, protection.as_ref())
    }

    pub fn file_access(&self, id: u32, c: u32, action: P) -> bool {
        self.users.get(&id).is_some_and(|u| u.member.channel == c)
            && self.allowed(id, action, Some(c), None)
    }

    /// Recompute visibility on permission changes. A move, join or rename only
    /// needs the affected member plus that member's own view.
    pub fn refresh(&mut self, changed: Option<u32>) {
        let members: Vec<_> = self.users.values().map(|u| u.member.clone()).collect();
        let changed_member = changed
            .and_then(|id| self.users.get(&id))
            .map(|u| u.member.clone());
        for (&id, user) in &mut self.users {
            let mut subscriptions = BTreeMap::new();
            let updates = match &changed_member {
                Some(m) if m.session != id => std::slice::from_ref(m),
                _ => members.as_slice(),
            };
            for member in updates {
                let room = member.channel;
                let visible = id == member.session
                    || *subscriptions.entry(room).or_insert_with(|| {
                        !user.ignored.contains(&room)
                            && self.catalog.powers(user.member.uid, Some(room)).allows(
                                P::Subscribe,
                                Some(&self.catalog.channels[&room].thresholds),
                                None,
                            )
                    });
                if visible {
                    if user.visible.insert(member.session)
                        || changed.is_none()
                        || changed == Some(member.session)
                    {
                        user.send(&ServerPacket::MemberUpdated(member.clone()));
                    }
                } else if user.visible.remove(&member.session) {
                    user.send(&ServerPacket::MemberRemoved(member.session));
                }
            }
        }
        self.router.publish(self);
    }

    pub fn commit(&mut self, next: Catalog) -> Result {
        self.store.save(&next).map_err(|e| {
            self.log(format!("database: {e}"));
            Failure::Internal
        })?;
        let old = std::mem::replace(&mut self.catalog, next);
        if old.channels != self.catalog.channels
            || old.groups != self.catalog.groups
            || old.memberships != self.catalog.memberships
        {
            for (&id, ch) in &self.catalog.channels {
                if old.channels.get(&id) != Some(ch) {
                    self.broadcast(ServerPacket::ChannelUpdated(ch.clone()));
                }
            }
            for id in old
                .channels
                .keys()
                .filter(|id| !self.catalog.channels.contains_key(id))
            {
                self.broadcast(ServerPacket::ChannelRemoved(*id));
            }
            for (&id, g) in &self.catalog.groups {
                if old.groups.get(&id) != Some(g) {
                    self.broadcast(ServerPacket::GroupUpdated(g.clone()));
                }
            }
            for id in old
                .groups
                .keys()
                .filter(|id| !self.catalog.groups.contains_key(id))
            {
                self.broadcast(ServerPacket::GroupRemoved(*id));
            }
            for user in self.users.values_mut() {
                user.member.groups = self.catalog.groups_for(user.member.uid);
                user.ignored
                    .retain(|id| self.catalog.channels.contains_key(id));
            }
            self.refresh(None);
        }
        Ok(())
    }

    pub fn grant(&mut self, uid: Uid, group: u32) -> Result {
        let mut next = self.catalog.clone();
        next.set_group(uid, group, true)?;
        self.commit(next)
    }

    pub fn ban(&mut self, b: Ban) -> Result {
        let now = now_ms() / 1000;
        if b.expires_unix_s.is_some_and(|t| t <= now) {
            return Err(Failure::Invalid);
        }
        let mut next = self.catalog.clone();
        next.bans
            .retain(|_, entry| entry.expires_unix_s.is_none_or(|t| t > now));
        if next.bans.len() >= 1024 {
            return Err(Failure::Full);
        }
        let id = next.bans.last_key_value().map_or(1, |(id, _)| id + 1);
        next.bans.insert(id, b.clone());
        self.commit(next)?;
        let victims: Vec<_> = self
            .users
            .iter()
            .filter_map(|(&id, u)| {
                applies(&b, u.member.uid, u.conn.remote_address().ip()).then_some(id)
            })
            .collect();
        for id in victims {
            self.kick(id, &b.reason)?;
        }
        self.log(format!("ban {id}"));
        Ok(())
    }

    pub fn kick(&mut self, id: u32, reason: &str) -> Result {
        let user = self.users.remove(&id).ok_or(Failure::NotFound)?;
        let stats = user.conn.stats();
        self.rx += stats.udp_rx.bytes;
        self.tx += stats.udp_tx.bytes;
        user.conn.close(1u32.into(), reason.as_bytes());
        for u in self.users.values_mut() {
            if u.visible.remove(&id) {
                u.send(&ServerPacket::MemberRemoved(id));
            }
        }
        self.router.publish(self);
        self.log(format!("left {id} {}", user.member.uid));
        self.cleanup(user.member.channel);
        Ok(())
    }

    pub fn cleanup(&mut self, mut room: u32) {
        while room != LOBBY
            && self
                .catalog
                .channels
                .get(&room)
                .is_some_and(|c| c.lifetime == Lifetime::Temporary)
        {
            let parent = self.catalog.channels[&room].parent;
            if self.remove_channel(room).is_err() {
                break;
            }
            let Some(p) = parent else {
                break;
            };
            room = p;
        }
    }

    pub fn remove_channel(&mut self, room: u32) -> Result {
        if room == LOBBY
            || self.users.values().any(|u| u.member.channel == room)
            || self
                .catalog
                .channels
                .values()
                .any(|c| c.parent == Some(room))
        {
            return Err(Failure::Conflict);
        }
        let mut next = self.catalog.clone();
        next.channels.remove(&room).ok_or(Failure::NotFound)?;
        next.passwords.remove(&room);
        for (&id, g) in &self.catalog.groups {
            if g.scope == Scope::Channel(room) {
                next.remove_group(id);
            }
        }
        let mut removed = Vec::new();
        next.files.retain(|&id, (c, _)| {
            if *c == room {
                removed.push(id);
                false
            } else {
                true
            }
        });
        self.commit(next)?;
        for id in removed {
            if let Err(e) = std::fs::remove_file(self.root.join("files").join(id.to_string())) {
                self.log(format!("file cleanup {id}: {e}"));
            }
        }
        Ok(())
    }
}
