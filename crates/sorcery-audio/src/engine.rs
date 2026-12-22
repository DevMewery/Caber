//! Device-independent 20 ms processing. The caller owns the network/session map.
use crate::{
    FRAME_SAMPLES, Frame, MAX_OPUS_BYTES, Uid,
    codec::{CodecError, Encoder},
    dsp::{Capture, CaptureSettings},
    jitter::JitterBuffer,
    mixer::{Level, Mixer},
    sound::{Sound, Soundpack},
};
use sorcery_proto::packets::Profile;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Peer {
    /// Local connection generation, distinct across tabs and reconnects.
    pub connection: u64,
    pub session: u32,
}

#[derive(Clone)]
pub struct OpusFrame {
    bytes: [u8; MAX_OPUS_BYTES],
    len: usize,
}

impl OpusFrame {
    pub fn from_payload(payload: &[u8]) -> Result<Self, AudioError> {
        if !(1..=MAX_OPUS_BYTES).contains(&payload.len()) {
            return Err(AudioError::Size);
        }
        let mut bytes = [0; MAX_OPUS_BYTES];
        bytes[..payload.len()].copy_from_slice(payload);
        Ok(Self {
            bytes,
            len: payload.len(),
        })
    }

    pub fn payload(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

#[derive(thiserror::Error, Debug)]
pub enum AudioError {
    #[error(transparent)]
    Codec(#[from] CodecError),
    #[error("Opus payload must fit in 1..=1275 bytes")]
    Size,
    #[error("active speaker limit reached")]
    Capacity,
}

#[derive(Default, Clone, Copy, PartialEq)]
pub struct Controls {
    pub capture: CaptureSettings,
    pub ptt: bool,
    pub deafen: bool,
    /// Mic test is local only, never sent to the network.
    pub monitor: bool,
    /// Unique transmit configuration ID. None disables network capture.
    pub transmit: Option<u64>,
}

struct Speaker {
    uid: Uid,
    jitter: JitterBuffer,
    last_seen: Instant,
}

pub struct Engine {
    encoder: Encoder,
    max_bytes: usize,
    capture: Capture,
    monitor: Option<Frame>,
    speakers: HashMap<Peer, Speaker>,
    mixer: Mixer,
    sounds: Soundpack,
    controls: Controls,
    reset_encoder: bool,
}

impl Engine {
    pub fn new(profile: Profile, bitrate_kbps: u16) -> Result<Self, AudioError> {
        Ok(Self {
            encoder: Encoder::new(profile, bitrate_kbps)?,
            max_bytes: MAX_OPUS_BYTES,
            capture: Capture::default(),
            monitor: None,
            speakers: HashMap::new(),
            mixer: Mixer::default(),
            sounds: Soundpack::default(),
            controls: Controls::default(),
            reset_encoder: false,
        })
    }

    /// `max_bytes` excludes QUIC and voice headers.
    pub fn configure(
        &mut self,
        profile: Profile,
        bitrate_kbps: u16,
        max_bytes: usize,
    ) -> Result<(), AudioError> {
        if max_bytes == 0 {
            return Err(AudioError::Size);
        }
        self.encoder = Encoder::new(profile, bitrate_kbps)?;
        self.max_bytes = max_bytes.min(MAX_OPUS_BYTES);
        Ok(())
    }

    pub fn controls(&self) -> Controls {
        self.controls
    }

    pub fn set_controls(&mut self, controls: Controls) {
        if controls != self.controls {
            self.capture = Capture::default();
            self.reset_encoder = true;
        }
        if !controls.monitor || controls.deafen || controls.capture.muted {
            self.monitor = None;
        }
        if controls.deafen {
            self.speakers.clear();
        }
        self.controls = controls;
    }

    pub fn level_dbfs(&self) -> f32 {
        self.capture.dbfs()
    }

    pub fn capture(&mut self, frame: &mut Frame) -> Result<Option<(u64, OpusFrame)>, AudioError> {
        let settings = self.controls;
        if settings.deafen
            || settings.capture.muted
            || (!settings.monitor && settings.transmit.is_none())
        {
            return Ok(None);
        }
        let send = self
            .capture
            .process(frame, settings.capture, settings.ptt || settings.monitor);
        if settings.monitor {
            self.monitor = Some(*frame);
            return Ok(None);
        }
        let Some(token) = settings.transmit.filter(|_| send) else {
            return Ok(None);
        };
        if self.reset_encoder {
            self.encoder.reset()?;
            self.reset_encoder = false;
        }
        let mut output = OpusFrame {
            bytes: [0; MAX_OPUS_BYTES],
            len: 0,
        };
        output.len = self
            .encoder
            .encode(frame, &mut output.bytes[..self.max_bytes])?;
        Ok(Some((token, output)))
    }

    pub fn set_level(&mut self, uid: Uid, level: Level) {
        self.mixer.set(uid, level);
        if level.muted || level.percent == 0 {
            self.speakers.retain(|_, s| s.uid != uid);
        }
    }

    pub fn play(&mut self, sound: Sound) {
        self.sounds.play(sound);
    }
    pub fn remove(&mut self, peer: Peer) {
        self.speakers.remove(&peer);
    }
    pub fn jitter(&self, peer: Peer) -> Option<&JitterBuffer> {
        self.speakers.get(&peer).map(|s| &s.jitter)
    }

    /// The UID must be resolved from the authenticated connection's roster.
    pub fn receive(
        &mut self,
        peer: Peer,
        uid: Uid,
        sequence: u32,
        arrival: Instant,
        payload: &[u8],
    ) -> Result<(), AudioError> {
        let level = self.mixer.level(uid);
        if self.controls.deafen || level.muted || level.percent == 0 {
            return Ok(());
        }
        if let Some(s) = self.speakers.get_mut(&peer).filter(|s| s.uid == uid) {
            s.jitter.push(sequence, arrival, payload)?;
            s.last_seen = s.last_seen.max(arrival);
        } else {
            if self.speakers.len() >= 128 && !self.speakers.contains_key(&peer) {
                return Err(AudioError::Capacity);
            }
            let mut jitter = JitterBuffer::new()?;
            jitter.push(sequence, arrival, payload)?;
            self.speakers.insert(
                peer,
                Speaker {
                    uid,
                    jitter,
                    last_seen: arrival,
                },
            );
        }
        Ok(())
    }

    /// Returns the number of failed decoders. One bad stream cannot block the rest.
    pub fn render(&mut self, now: Instant, dst: &mut Frame) -> usize {
        dst.fill(0.);
        let mut errors = 0;
        let mut scratch = [0.; FRAME_SAMPLES];
        self.speakers.retain(|_, s| {
            if now.saturating_duration_since(s.last_seen) >= Duration::from_secs(2) {
                return false;
            }
            match s.jitter.render(&mut scratch) {
                Ok(true) => self.mixer.add(s.uid, &scratch, dst),
                Ok(false) => (),
                Err(_) => {
                    errors += 1;
                    return false;
                }
            }
            true
        });
        if let Some(local) = self.monitor.take() {
            for (s, m) in dst.iter_mut().zip(local) {
                *s += m;
            }
        }
        self.sounds.mix(dst);
        if self.controls.deafen {
            dst.fill(0.);
        } else {
            Mixer::finish(dst);
        }
        errors
    }
}
