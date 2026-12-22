//! One bounded playout queue and one stateful Opus decoder per speaker.
use std::time::{Duration, Instant};

use audiopus::{
    Channels,
    coder::{Decoder, GenericCtl},
};

use crate::{
    FRAME_SAMPLES, Frame, MAX_OPUS_BYTES,
    codec::{CodecError, RATE},
};

const WINDOW: usize = 16;
const MAX_PLC: usize = 3;
const MIN_DELAY: usize = 2;
const MAX_DELAY: usize = 6;
const RESTART: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, Copy, Default)]
pub struct JitterStats {
    pub received: u64,
    pub decoded: u64,
    pub concealed: u64,
    pub late: u64,
    pub duplicates: u64,
    pub reordered: u64,
    pub resets: u64,
    pub invalid: u64,
    pub queued: usize,
    pub target_frames: usize,
    pub jitter_ms: f64,
}

pub struct JitterBuffer {
    decoder: Decoder,
    // At most WINDOW consecutive sequence numbers are admissible, so the
    // low bits uniquely identify each resident packet, even across wrap.
    slots: Vec<Vec<u8>>,
    next: u32,
    newest: Option<(u32, Instant)>,
    started: bool,
    delay: usize,
    losses: usize,
    stats: JitterStats,
}

fn index(sequence: u32) -> usize {
    sequence as usize & (WINDOW - 1)
}

impl JitterBuffer {
    pub fn new() -> Result<Self, CodecError> {
        Ok(Self {
            decoder: Decoder::new(RATE, Channels::Mono)?,
            slots: (0..WINDOW)
                .map(|_| Vec::with_capacity(MAX_OPUS_BYTES))
                .collect(),
            next: 0,
            newest: None,
            started: false,
            delay: 0,
            losses: 0,
            stats: JitterStats {
                target_frames: MIN_DELAY,
                ..Default::default()
            },
        })
    }

    pub fn stats(&self) -> JitterStats {
        self.stats
    }

    fn restart(&mut self, sequence: u32) -> Result<(), CodecError> {
        if self.newest.is_some() {
            self.decoder.reset_state()?;
            self.stats.resets += 1;
            self.slots.iter_mut().for_each(Vec::clear);
            self.stats.queued = 0;
        }
        self.newest = None;
        self.next = sequence;
        self.delay = 0;
        self.losses = 0;
        self.started = false;
        Ok(())
    }

    pub fn push(
        &mut self,
        sequence: u32,
        arrival: Instant,
        payload: &[u8],
    ) -> Result<(), CodecError> {
        self.stats.received += 1;
        if payload.is_empty()
            || payload.len() > MAX_OPUS_BYTES
            || !matches!(
                self.decoder.nb_samples(payload.try_into()?),
                Ok(FRAME_SAMPLES)
            )
        {
            self.stats.invalid += 1;
            return Err(CodecError::InvalidPacket);
        }

        if let Some((high, time)) = self.newest {
            let offset = sequence.wrapping_sub(self.next) as i32;
            let advance = sequence.wrapping_sub(high) as i32;
            let elapsed = arrival.saturating_duration_since(time);
            // A sender may pause sequence numbering during silence.
            let resumed = self.losses == MAX_PLC && self.stats.queued == 0 && advance > 0;
            // Sequence numbers belong to a session. A reconnect uses a new
            // Peer; delayed duplicates must not revive the old talkspurt.
            if elapsed >= RESTART && advance <= 0 {
                self.stats.late += 1;
                return Ok(());
            }
            if elapsed >= RESTART || offset >= WINDOW as i32 || resumed {
                self.restart(sequence)?;
            } else if offset < 0 {
                // Before the first deadline an earlier packet can still fit.
                if !self.started && high.wrapping_sub(sequence) < WINDOW as u32 {
                    self.next = sequence;
                } else {
                    self.stats.late += 1;
                    return Ok(());
                }
            }
        } else {
            self.restart(sequence)?;
        }

        let slot = &mut self.slots[index(sequence)];
        if !slot.is_empty() {
            self.stats.duplicates += 1;
            return Ok(());
        }
        slot.extend_from_slice(payload);
        self.stats.queued += 1;
        if let Some((high, time)) = self.newest {
            let advance = sequence.wrapping_sub(high) as i32;
            if advance <= 0 {
                self.stats.reordered += 1;
                return Ok(());
            }
            // RFC 3550 transit variation, excluding reorders and talkspurt gaps.
            let elapsed = arrival.saturating_duration_since(time).as_secs_f64() * 1000.;
            let variation = (elapsed - 20. * f64::from(advance)).abs();
            self.stats.jitter_ms += (variation - self.stats.jitter_ms) / 16.;
            self.stats.target_frames =
                (MIN_DELAY + (self.stats.jitter_ms / 5.).round() as usize).min(MAX_DELAY);
        }
        self.newest = Some((sequence, arrival));
        Ok(())
    }

    /// Call once per 20 ms. `true` includes PLC; `false` always writes silence.
    pub fn render(&mut self, out: &mut Frame) -> Result<bool, CodecError> {
        out.fill(0.);
        if self.stats.queued == 0 && (!self.started || self.losses == MAX_PLC) {
            return Ok(false);
        }
        let slot = &mut self.slots[index(self.next)];
        // Grow latency only at startup or a missing deadline. Shrink on
        // restart rather than skipping good audio mid-sentence.
        if self.delay < self.stats.target_frames && (!self.started || slot.is_empty()) {
            self.delay += 1;
            return Ok(false);
        }
        self.started = true;
        self.next = self.next.wrapping_add(1);
        if !slot.is_empty() {
            let result = self.decoder.decode_float(
                Some(slot.as_slice().try_into()?),
                out.as_mut_slice().try_into()?,
                false,
            );
            slot.clear();
            self.stats.queued -= 1;
            if matches!(result, Ok(FRAME_SAMPLES)) {
                self.losses = 0;
                self.stats.decoded += 1;
                return Ok(true);
            }
            // A valid TOC doesn't guarantee a decodable body.
            self.stats.invalid += 1;
            out.fill(0.);
        }
        if self.losses == MAX_PLC {
            return Ok(false);
        }
        self.decoder
            .decode_float(None, out.as_mut_slice().try_into()?, false)?;
        self.losses += 1;
        self.stats.concealed += 1;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::Encoder;
    use sorcery_proto::packets::Profile;

    fn packets(count: usize) -> Vec<Vec<u8>> {
        let mut encoder = Encoder::new(Profile::Voice, 48).unwrap();
        (0..count)
            .map(|k| {
                let mut packet = vec![0; MAX_OPUS_BYTES];
                let frame =
                    std::array::from_fn(|i| ((i + k * FRAME_SAMPLES) as f32 * 0.06).sin() * 0.5);
                let n = encoder.encode(&frame, &mut packet).unwrap();
                packet.truncate(n);
                packet
            })
            .collect()
    }

    #[test]
    fn reordering_across_wrap_matches_ordered_decode() -> Result<(), CodecError> {
        let mut queue = JitterBuffer::new()?;
        let packets = packets(3);
        let now = Instant::now();
        for i in [1, 0, 1, 2] {
            queue.push(u32::MAX.wrapping_add(i), now, &packets[i as usize])?;
        }
        let mut reference = Decoder::new(RATE, Channels::Mono)?;
        let mut out = [1.; FRAME_SAMPLES];
        for _ in 0..queue.stats().target_frames {
            assert!(!queue.render(&mut out)?);
            assert_eq!(out, [0.; FRAME_SAMPLES]);
        }
        for packet in packets {
            let mut expected = [0.; FRAME_SAMPLES];
            reference.decode_float(
                Some(packet.as_slice().try_into()?),
                expected.as_mut_slice().try_into()?,
                false,
            )?;
            assert!(queue.render(&mut out)?);
            assert_eq!(out, expected);
        }
        assert_eq!(queue.stats().duplicates, 1);
        assert_eq!(queue.stats().reordered, 1);
        assert_eq!(queue.stats().decoded, 3);
        Ok(())
    }

    #[test]
    fn loss_late_silence_and_resume() -> Result<(), CodecError> {
        let mut queue = JitterBuffer::new()?;
        let p = packets(4);
        let t = Instant::now();
        let mut out = [0.; FRAME_SAMPLES];
        queue.push(10, t, &p[0])?;
        queue.push(12, t + Duration::from_millis(40), &p[2])?;
        for _ in 0..MIN_DELAY {
            assert!(!queue.render(&mut out)?);
        }
        assert!(queue.render(&mut out)?);
        assert!(queue.render(&mut out)?);
        assert!(out.iter().any(|x| x.abs() > 0.001));
        queue.push(11, t + Duration::from_millis(60), &p[1])?;
        assert_eq!(queue.stats().late, 1);
        assert!(queue.render(&mut out)?);
        assert_eq!(queue.stats().decoded, 2);
        for _ in 0..MAX_PLC {
            assert!(queue.render(&mut out)?);
        }
        for _ in 0..5 {
            assert!(!queue.render(&mut out)?);
            assert_eq!(out, [0.; FRAME_SAMPLES]);
        }
        assert_eq!(queue.stats().concealed, (1 + MAX_PLC) as u64);
        queue.push(13, t + Duration::from_millis(250), &p[3])?;
        for _ in 0..MIN_DELAY {
            assert!(!queue.render(&mut out)?);
        }
        assert!(queue.render(&mut out)?);
        assert_eq!(queue.stats().decoded, 3);
        Ok(())
    }

    #[test]
    fn jitter_adapts_and_discontinuities_bound_storage() -> Result<(), CodecError> {
        let mut queue = JitterBuffer::new()?;
        let p = &packets(1)[0];
        let t = Instant::now();
        queue.push(1, t, p)?;
        queue.push(2, t + Duration::from_millis(160), p)?;
        assert!(queue.stats().target_frames > MIN_DELAY);
        for i in 3..100 {
            queue.push(i, t + Duration::from_millis(160 + u64::from(i - 2) * 20), p)?;
            assert!(queue.stats().queued <= WINDOW);
        }
        assert_eq!(queue.stats().target_frames, MIN_DELAY);
        queue.push(10000, t + Duration::from_millis(2120), p)?;
        assert_eq!(queue.stats().queued, 1);
        queue.push(10000, t + Duration::from_secs(3), p)?;
        queue.push(9999, t + Duration::from_secs(3), p)?;
        assert_eq!(queue.stats().late, 2);
        assert_eq!(queue.next, 10000);
        queue.push(10001, t + Duration::from_secs(3), p)?;
        assert_eq!(queue.stats().queued, 1);
        assert_eq!(queue.next, 10001);
        Ok(())
    }

    #[test]
    fn bad_duration_or_size_does_not_flush_audio() -> Result<(), CodecError> {
        let mut queue = JitterBuffer::new()?;
        let now = Instant::now();
        queue.push(7, now, &packets(1)[0])?;
        for invalid in [&[][..], &[0][..], &[0; MAX_OPUS_BYTES + 1][..]] {
            assert!(queue.push(999, now, invalid).is_err());
        }
        assert_eq!(queue.stats().invalid, 3);
        assert_eq!(queue.stats().queued, 1);
        assert_eq!(queue.stats().resets, 0);
        Ok(())
    }
}
