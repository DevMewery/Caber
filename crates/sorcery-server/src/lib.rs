#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use sorcery_proto::{identity::Uid, packets::*};
use std::collections::BTreeMap;

pub mod admin;
mod commands;
mod files;
mod network;
mod router;
mod state;
pub mod storage;
pub use network::Server;
use network::Shared;
pub use sorcery_transport as wire;
use state::{State, User};

pub const LOBBY: u32 = 1;
pub const GUEST: u32 = 1;
pub const ADMIN: u32 = 2;

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Catalog {
    pub channels: BTreeMap<u32, Channel>,
    pub passwords: BTreeMap<u32, String>,
    pub groups: BTreeMap<u32, Group>,
    pub memberships: BTreeMap<Uid, Vec<u32>>,
    pub keys: BTreeMap<[u8; 32], u32>,
    pub bans: BTreeMap<u64, Ban>,
    pub files: BTreeMap<u64, (u32, FileInfo)>,
}
