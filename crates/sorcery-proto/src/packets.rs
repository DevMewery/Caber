//! v1 postcard enum order is part of the wire contract.
use crate::{
    codec::Packet,
    identity::{LoginProof, Uid},
    permissions::Permissions,
};
use serde::{Deserialize, Serialize};
use std::net::IpAddr;

pub type SessionId = u32;
pub type ChannelId = u32;
pub type GroupId = u32;

pub(crate) fn label(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= 128 && !s.chars().any(char::is_control)
}

fn password_ok(s: &Option<String>) -> bool {
    s.as_ref().is_none_or(|v| v.len() <= 256)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Lifetime {
    Permanent,
    SemiPermanent,
    Temporary,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Profile {
    Voice,
    Music,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Channel {
    pub id: ChannelId,
    pub parent: Option<ChannelId>,
    pub order: i32,
    pub name: String,
    pub topic: String,
    pub lifetime: Lifetime,
    pub locked: bool,
    pub slots: Option<u16>,
    pub profile: Profile,
    pub bitrate_kbps: u16,
    /// Thresholds for every action. Never aggregate this into a member's grants.
    pub thresholds: Permissions,
}

impl Channel {
    pub fn valid(&self) -> bool {
        self.thresholds.is_threshold_only()
            && self.parent != Some(self.id)
            && label(&self.name)
            && self.topic.len() <= 4096
            && self.slots.is_none_or(|n| (1..=1024).contains(&n))
            && (8..=510).contains(&self.bitrate_kbps)
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PasswordChange {
    Keep,
    Remove,
    Set(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Scope {
    Server,
    Channel(ChannelId),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    pub id: GroupId,
    pub name: String,
    pub scope: Scope,
    pub permissions: Permissions,
    /// Raw 16x16 RGBA, row-major.
    pub icon: Option<Vec<u8>>,
}

impl Group {
    fn valid(&self) -> bool {
        label(&self.name) && self.icon.as_ref().is_none_or(|p| p.len() == 1024)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub muted: bool,
    pub deafened: bool,
    pub away: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub session: SessionId,
    pub uid: Uid,
    pub nick: String,
    pub channel: ChannelId,
    pub groups: Vec<GroupId>,
    pub status: Status,
    pub talk_granted: bool,
}

impl Member {
    pub(crate) fn valid(&self) -> bool {
        label(&self.nick) && self.groups.len() <= 256
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BanTarget {
    User(Uid),
    Ip(IpAddr),
    Both(Uid, IpAddr),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ban {
    pub target: BanTarget,
    pub expires_unix_s: Option<u64>,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Chat {
    Server,
    Channel(ChannelId),
    Private(SessionId),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WhisperTarget {
    User(Uid),
    Group(GroupId),
    Channel(ChannelId),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionInfo {
    pub session: SessionId,
    pub uid: Uid,
    pub os: String,
    pub ping_us: u32,
    pub jitter_us: u32,
    pub loss_basis_points: u16,
    pub bitrate_bps: u32,
    pub uptime_s: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileInfo {
    pub id: u64,
    pub name: String,
    pub size: u64,
    pub blake3: [u8; 32],
}

fn filename(name: &str) -> bool {
    label(name) && !name.contains(['/', '\\', ':']) && !matches!(name, "." | "..")
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Failure {
    Authentication,
    Banned,
    Full,
    Denied,
    NotFound,
    Conflict,
    Invalid,
    RateLimited,
    Internal,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClientPacket {
    Ping(u64),
    Login {
        proof: LoginProof,
        nick: String,
        os: String,
        password: Option<String>,
    },
    SetStatus(Status),
    Rename(String),
    UsePrivilegeKey(String),
    Join {
        channel: ChannelId,
        password: Option<String>,
    },
    Subscribe(ChannelId, bool),
    SaveChannel {
        create: bool,
        channel: Channel,
        password: PasswordChange,
    },
    DeleteChannel(ChannelId),
    Move(SessionId, ChannelId),
    GrantTalk(SessionId, bool),
    Kick {
        session: SessionId,
        scope: Scope,
        reason: String,
    },
    Ban(Ban),
    Unban(u64),
    ListBans,
    SaveGroup(Group),
    DeleteGroup(GroupId),
    SetMembership {
        uid: Uid,
        group: GroupId,
        enabled: bool,
    },
    WhisperList {
        id: u32,
        targets: Vec<WhisperTarget>,
    },
    Message(Chat, String),
    Poke(SessionId, String),
    ListFiles(ChannelId),
    DeleteFile(ChannelId, u64),
    Inspect(SessionId),
    Disconnect,
}

impl Packet for ClientPacket {
    const FAMILY: u8 = 1;
    const MAX: usize = 65536;
    fn valid(&self) -> bool {
        match self {
            Self::Login {
                nick, os, password, ..
            } => label(nick) && label(os) && password_ok(password),
            Self::Rename(n) => label(n),
            Self::UsePrivilegeKey(k) => !k.is_empty() && k.len() <= 256,
            Self::Join { password, .. } => password_ok(password),
            Self::SaveChannel {
                channel, password, ..
            } => {
                channel.valid()
                    && !matches!(password, PasswordChange::Set(p) if p.is_empty() || p.len()>256)
            }
            Self::SaveGroup(g) => g.valid(),
            Self::WhisperList { targets, .. } => targets.len() <= 256,
            Self::Kick { reason, .. } | Self::Ban(Ban { reason, .. }) => reason.len() <= 512,
            Self::Message(_, s) => !s.is_empty() && s.len() <= 8192,
            Self::Poke(_, s) => s.len() <= 512,
            _ => true,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServerPacket {
    Pong(u64),
    Challenge([u8; 32]),
    Welcome {
        session: SessionId,
        name: String,
        message: String,
        slots: u16,
    },
    ChannelUpdated(Channel),
    ChannelRemoved(ChannelId),
    MemberUpdated(Member),
    MemberRemoved(SessionId),
    GroupUpdated(Group),
    GroupRemoved(GroupId),
    SnapshotEnd,
    BanEntry(u64, Ban),
    BansEnd,
    FileEntry(ChannelId, FileInfo),
    FilesEnd(ChannelId),
    Message {
        sender: SessionId,
        chat: Chat,
        text: String,
        unix_ms: u64,
    },
    Poke(SessionId, String),
    Info(ConnectionInfo),
    Log(String),
    Accepted,
    Rejected(Failure),
    Disconnected(String),
}

impl Packet for ServerPacket {
    const FAMILY: u8 = 2;
    const MAX: usize = 65536;
    fn valid(&self) -> bool {
        match self {
            Self::Welcome {
                name,
                message,
                slots,
                ..
            } => label(name) && message.len() <= 8192 && (8..=1024).contains(slots),
            Self::ChannelUpdated(c) => c.valid(),
            Self::MemberUpdated(m) => m.valid(),
            Self::GroupUpdated(g) => g.valid(),
            Self::BanEntry(_, b) => b.reason.len() <= 512,
            Self::FileEntry(_, f) => filename(&f.name),
            Self::Message { text, .. } | Self::Log(text) => text.len() <= 8192,
            Self::Poke(_, s) | Self::Disconnected(s) => s.len() <= 512,
            Self::Info(i) => label(&i.os) && i.loss_basis_points <= 10000,
            _ => true,
        }
    }
}

/// One bidirectional low-priority stream per transfer. Bytes follow Ready.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Transfer {
    Upload {
        channel: ChannelId,
        name: String,
        size: u64,
        blake3: [u8; 32],
    },
    Download {
        channel: ChannelId,
        file: u64,
    },
    Ready(FileInfo),
    Complete,
    Rejected(Failure),
}

impl Packet for Transfer {
    const FAMILY: u8 = 3;
    const MAX: usize = 512;
    fn valid(&self) -> bool {
        match self {
            Self::Upload { name, .. } => filename(name),
            Self::Ready(file) => filename(&file.name),
            _ => true,
        }
    }
}
