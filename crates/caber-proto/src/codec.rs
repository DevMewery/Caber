//! Reliable stream framing. Read the prefix first and bound the allocation with `frame_size`.
use crate::VERSION;
use serde::{Serialize, de::DeserializeOwned};

pub const PREFIX: usize = 8;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("incomplete frame")]
    Incomplete,
    #[error("wrong magic, version or packet family")]
    Header,
    #[error("invalid frame length")]
    Size,
    #[error("trailing data")]
    Trailing,
    #[error("invalid packet field")]
    Field,
    #[error("invalid postcard payload: {0}")]
    Payload(postcard::Error),
    #[error("admin authentication failed")]
    Authentication,
    #[error("OS random source unavailable")]
    Entropy,
}

pub trait Packet: Serialize + DeserializeOwned {
    const FAMILY: u8;
    const MAX: usize;
    fn valid(&self) -> bool;
}

fn tag<T: Packet>() -> [u8; 4] {
    [b'C', b'B', VERSION, T::FAMILY]
}

pub fn frame_size<T: Packet>(prefix: &[u8]) -> Result<usize, Error> {
    let h = prefix.get(..PREFIX).ok_or(Error::Incomplete)?;
    if h[..4] != tag::<T>() {
        return Err(Error::Header);
    }
    let len = u32::from_be_bytes([h[4], h[5], h[6], h[7]]) as usize;
    if len == 0 || len > T::MAX {
        return Err(Error::Size);
    }
    len.checked_add(PREFIX).ok_or(Error::Size)
}

pub fn encode<T: Packet>(value: &T) -> Result<Vec<u8>, Error> {
    if !value.valid() {
        return Err(Error::Field);
    }
    let body = postcard::to_allocvec(value).map_err(Error::Payload)?;
    if body.is_empty() || body.len() > T::MAX {
        return Err(Error::Size);
    }
    let len = u32::try_from(body.len()).map_err(|_| Error::Size)?;
    let mut out = Vec::with_capacity(PREFIX + body.len());
    out.extend(tag::<T>());
    out.extend(len.to_be_bytes());
    out.extend(body);
    Ok(out)
}

pub fn take<T: Packet>(bytes: &[u8]) -> Result<(T, &[u8]), Error> {
    let size = frame_size::<T>(bytes)?;
    let body = bytes.get(PREFIX..size).ok_or(Error::Incomplete)?;
    let (packet, extra) = postcard::take_from_bytes::<T>(body).map_err(Error::Payload)?;
    if !extra.is_empty() {
        return Err(Error::Trailing);
    }
    if !packet.valid() {
        return Err(Error::Field);
    }
    Ok((packet, &bytes[size..]))
}

pub fn decode<T: Packet>(bytes: &[u8]) -> Result<T, Error> {
    let (packet, extra) = take(bytes)?;
    if !extra.is_empty() {
        return Err(Error::Trailing);
    }
    Ok(packet)
}
