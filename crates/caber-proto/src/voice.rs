//! One 20 ms Opus packet per datagram. Sequence numbers wrap at 2^32.
use crate::VERSION;

pub const HEADER_LEN: usize = 16;
pub const MAX_OPUS_BYTES: usize = 1275;
pub const FRAME_SAMPLES: usize = 960;
pub const SAMPLE_RATE: u32 = 48_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Channel(u32),
    /// Session-local list ID registered over the reliable stream.
    Whisper(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoiceHeader {
    pub sender: u32,
    pub sequence: u32,
    pub route: Route,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum VoiceError {
    #[error("invalid Opus datagram size")]
    Size,
    #[error("unknown voice header or route")]
    Header,
    #[error("sender does not match authenticated session")]
    Sender,
}

impl VoiceHeader {
    /// Writes only the prefix. The encoder can fill the tail directly.
    pub fn write(self, dst: &mut [u8]) -> Result<(), VoiceError> {
        let out = dst.get_mut(..HEADER_LEN).ok_or(VoiceError::Size)?;
        let (kind, id) = match self.route {
            Route::Channel(id) => (0, id),
            Route::Whisper(id) => (1, id),
        };
        out[..4].copy_from_slice(&[b'C', b'B', VERSION, kind]);
        out[4..8].copy_from_slice(&self.sender.to_be_bytes());
        out[8..12].copy_from_slice(&self.sequence.to_be_bytes());
        out[12..16].copy_from_slice(&id.to_be_bytes());
        Ok(())
    }
}

pub fn parse(data: &[u8]) -> Result<(VoiceHeader, &[u8]), VoiceError> {
    if !(HEADER_LEN + 1..=HEADER_LEN + MAX_OPUS_BYTES).contains(&data.len()) {
        return Err(VoiceError::Size);
    }
    let (h, payload) = data.split_at(HEADER_LEN);
    if h[..3] != [b'C', b'B', VERSION] {
        return Err(VoiceError::Header);
    }
    let read = |i: usize| u32::from_be_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]);
    let route = match h[3] {
        0 => Route::Channel(read(12)),
        1 => Route::Whisper(read(12)),
        _ => return Err(VoiceError::Header),
    };
    Ok((
        VoiceHeader {
            sender: read(4),
            sequence: read(8),
            route,
        },
        payload,
    ))
}

/// The router must additionally authorize the route and talk power.
pub fn parse_from(data: &[u8], session: u32) -> Result<(VoiceHeader, &[u8]), VoiceError> {
    let packet = parse(data)?;
    if packet.0.sender != session {
        return Err(VoiceError::Sender);
    }
    Ok(packet)
}
