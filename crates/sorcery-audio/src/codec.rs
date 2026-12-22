//! Mono Opus, one 20 ms frame per datagram.
use audiopus::{Application, Bitrate, Channels, SampleRate, coder};
use sorcery_proto::packets::Profile;

use crate::{Frame, MAX_OPUS_BYTES, SAMPLE_RATE};

pub(crate) const RATE: SampleRate = SampleRate::Hz48000;
const _: () = assert!(SAMPLE_RATE == RATE as u32);

#[derive(Debug, thiserror::Error)]
pub enum CodecError {
    #[error("Opus bitrate {0} kbps is outside 8..=510")]
    Bitrate(u16),
    #[error("empty Opus output buffer")]
    EmptyBuffer,
    #[error("expected a single 20 ms Opus packet within the datagram limit")]
    InvalidPacket,
    #[error(transparent)]
    Opus(#[from] audiopus::Error),
}

pub struct Encoder(coder::Encoder);

impl Encoder {
    pub fn reset(&mut self) -> Result<(), CodecError> {
        use audiopus::coder::GenericCtl;
        Ok(self.0.reset_state()?)
    }

    pub fn new(profile: Profile, bitrate_kbps: u16) -> Result<Self, CodecError> {
        if !(8..=510).contains(&bitrate_kbps) {
            return Err(CodecError::Bitrate(bitrate_kbps));
        }
        let application = match profile {
            Profile::Voice => Application::Voip,
            Profile::Music => Application::Audio,
        };
        let mut encoder = coder::Encoder::new(RATE, Channels::Mono, application)?;
        encoder.set_complexity(if profile == Profile::Voice { 4 } else { 8 })?;
        encoder.set_bitrate(Bitrate::BitsPerSecond(i32::from(bitrate_kbps) * 1000))?;
        Ok(Self(encoder))
    }

    /// Let Opus budget the packet for the available space; never truncate it.
    pub fn encode(&mut self, frame: &Frame, dst: &mut [u8]) -> Result<usize, CodecError> {
        let cap = dst.len().min(MAX_OPUS_BYTES);
        if cap == 0 {
            return Err(CodecError::EmptyBuffer);
        }
        Ok(self.0.encode_float(frame, &mut dst[..cap])?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FRAME_SAMPLES;

    #[test]
    fn bitrate_and_buffer_limits() {
        for rate in [0, 7, 511, u16::MAX] {
            assert!(matches!(
                Encoder::new(Profile::Voice, rate),
                Err(CodecError::Bitrate(_))
            ));
        }
        let mut encoder = Encoder::new(Profile::Voice, 32).unwrap();
        assert!(encoder.encode(&[0.; FRAME_SAMPLES], &mut []).is_err());
    }

    #[test]
    fn capped_packets_decode_at_both_bitrate_extremes() -> Result<(), CodecError> {
        let frame = std::array::from_fn(|i| (i as f32 * 0.06).sin() * 0.5);
        for (profile, rate) in [(Profile::Voice, 8), (Profile::Music, 510)] {
            let mut encoder = Encoder::new(profile, rate)?;
            let mut decoder = coder::Decoder::new(RATE, Channels::Mono)?;
            for cap in [96, MAX_OPUS_BYTES + 50] {
                let mut bytes = [0xaa; MAX_OPUS_BYTES + 50];
                let n = encoder.encode(&frame, &mut bytes[..cap])?;
                assert!((1..=cap.min(MAX_OPUS_BYTES)).contains(&n));
                assert!(bytes[cap.min(MAX_OPUS_BYTES)..].iter().all(|&b| b == 0xaa));
                let mut out = [0.; FRAME_SAMPLES];
                assert_eq!(
                    decoder.decode_float(
                        Some(bytes[..n].try_into()?),
                        out.as_mut_slice().try_into()?,
                        false
                    )?,
                    FRAME_SAMPLES
                );
                assert!(out.iter().any(|x| x.abs() > 0.01));
            }
        }
        Ok(())
    }
}
