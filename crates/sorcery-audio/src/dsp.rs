use crate::Frame;
use nnnoiseless::DenoiseState;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Activation {
    #[default]
    Vad,
    PushToTalk,
    Continuous,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CaptureSettings {
    pub activation: Activation,
    pub denoise: bool,
    pub muted: bool,
    pub open_dbfs: f32,
    pub close_dbfs: f32,
    /// Number of additional 20 ms frames sent below the closing threshold.
    pub hangover_frames: u32,
}

impl Default for CaptureSettings {
    fn default() -> Self {
        Self {
            activation: Activation::Vad,
            denoise: true,
            muted: false,
            open_dbfs: -40.0,
            close_dbfs: -48.0,
            hangover_frames: 10,
        }
    }
}

const FLOOR: f32 = -120.0;

pub struct Capture {
    denoiser: Box<DenoiseState<'static>>,
    primed: bool,
    level: f32,
    open: bool,
    remaining: u32,
}

impl Default for Capture {
    fn default() -> Self {
        Self {
            denoiser: DenoiseState::new(),
            primed: false,
            level: FLOOR,
            open: false,
            remaining: 0,
        }
    }
}

impl Capture {
    /// RMS of the last processed frame, before VAD gating, floored at -120 dBFS.
    pub fn dbfs(&self) -> f32 {
        self.level
    }

    /// Processes normalized mono PCM in place. Only send frames returning true.
    #[must_use]
    pub fn process(&mut self, frame: &mut Frame, settings: CaptureSettings, ptt: bool) -> bool {
        if settings.muted || (settings.activation == Activation::PushToTalk && !ptt) {
            frame.fill(0.0);
            self.level = FLOOR;
            self.open = false;
            self.primed = false;
            return false;
        }

        for sample in &mut *frame {
            *sample = if sample.is_finite() {
                sample.clamp(-1.0, 1.0)
            } else {
                0.0
            };
        }
        if settings.denoise {
            let mut input = [0.0; DenoiseState::FRAME_SIZE];
            let (first, second) = frame.split_at_mut(DenoiseState::FRAME_SIZE);
            for block in [first, second] {
                for (pcm, &sample) in input.iter_mut().zip(block.iter()) {
                    *pcm = (sample * 32768.0).min(32767.0);
                }
                self.denoiser.process_frame(block, &input);
                // RNNoise delays audio by one block. Discard stale output after a gap.
                if !self.primed {
                    block.fill(0.0);
                    self.primed = true;
                }
                for sample in block {
                    *sample = (*sample / 32768.0).clamp(-1.0, 1.0);
                }
            }
        } else {
            self.primed = false;
        }

        let power = frame.iter().map(|x| x * x).sum::<f32>() / frame.len() as f32;
        self.level = (10.0 * power.log10()).max(FLOOR);
        if settings.activation != Activation::Vad {
            self.open = false;
            return true;
        }

        let threshold = if self.open {
            settings.close_dbfs.min(settings.open_dbfs)
        } else {
            settings.open_dbfs
        };
        if self.level >= threshold {
            self.open = true;
            self.remaining = settings.hangover_frames;
        } else if self.open && self.remaining > 0 {
            self.remaining -= 1;
        } else {
            self.open = false;
        }
        self.open
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hysteresis_and_hangover_rearm() {
        let mut capture = Capture::default();
        let settings = CaptureSettings {
            denoise: false,
            open_dbfs: -30.0,
            close_dbfs: -50.0,
            hangover_frames: 2,
            ..Default::default()
        };
        for (amplitude, send) in [
            (0.01, false),
            (0.1, true),
            (0.01, true),
            (0.0, true),
            (0.01, true),
            (0.0, true),
            (0.0, true),
            (0.0, false),
            (0.01, false),
        ] {
            assert_eq!(
                capture.process(&mut [amplitude; 960], settings, false),
                send
            );
        }
        assert!((capture.dbfs() + 40.0).abs() < 0.01);
    }

    #[test]
    fn mute_overrides_all_modes_and_clears_vad() {
        let mut capture = Capture::default();
        let mut settings = CaptureSettings {
            denoise: false,
            ..Default::default()
        };
        for activation in [
            Activation::Vad,
            Activation::PushToTalk,
            Activation::Continuous,
        ] {
            settings.activation = activation;
            settings.muted = false;
            assert!(capture.process(&mut [0.5; 960], settings, true));
            settings.muted = true;
            let mut frame = [0.5; 960];
            assert!(!capture.process(&mut frame, settings, true));
            assert_eq!(frame, [0.0; 960]);
            settings.muted = false;
            assert_eq!(
                capture.process(&mut [0.0; 960], settings, false),
                activation == Activation::Continuous
            );
        }
    }

    #[test]
    fn both_blocks_match_streaming_rnnoise() {
        let mut capture = Capture::default();
        let mut reference = DenoiseState::new();
        let settings = CaptureSettings {
            activation: Activation::Continuous,
            denoise: true,
            ..Default::default()
        };
        for n in 0..3 {
            let input: Frame = std::array::from_fn(|i| ((n * 960 + i) as f32 * 0.05).sin() * 0.3);
            let mut frame = input;
            assert!(capture.process(&mut frame, settings, false));
            for (k, block) in input.chunks(480).enumerate() {
                let pcm: [f32; 480] = std::array::from_fn(|i| block[i] * 32768.0);
                let mut expected = [0.0; 480];
                reference.process_frame(&mut expected, &pcm);
                if n == 0 && k == 0 {
                    expected.fill(0.0);
                }
                for (i, sample) in expected.iter().enumerate() {
                    assert!((frame[k * 480 + i] - sample / 32768.0).abs() < 1e-6);
                }
            }
        }
    }
}
