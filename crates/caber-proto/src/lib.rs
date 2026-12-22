#![forbid(unsafe_code)]

pub const VERSION: u8 = 1;
pub const DEFAULT_PORT: u16 = 9987;

pub mod admin;
pub mod codec;
pub mod identity;
pub mod packets;
pub mod paths;
pub mod permissions;
pub mod voice;
