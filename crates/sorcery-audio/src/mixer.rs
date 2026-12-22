use crate::{Frame, Uid};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Level {
    pub percent: u16,
    pub muted: bool,
}

impl Default for Level {
    fn default() -> Self {
        Self {
            percent: 100,
            muted: false,
        }
    }
}

#[derive(Default)]
pub struct Mixer {
    levels: HashMap<Uid, Level>,
}

impl Mixer {
    pub fn set(&mut self, uid: Uid, mut level: Level) {
        level.percent = level.percent.min(200);
        if level == Level::default() {
            self.levels.remove(&uid);
        } else {
            self.levels.insert(uid, level);
        }
    }

    pub fn level(&self, uid: Uid) -> Level {
        self.levels.get(&uid).copied().unwrap_or_default()
    }

    /// Accumulate first, saturate once after sound effects and mic monitor.
    pub fn add(&self, uid: Uid, src: &Frame, dst: &mut Frame) {
        let level = self.level(uid);
        if level.muted || level.percent == 0 {
            return;
        }
        let gain = f32::from(level.percent) * 0.01;
        for (sum, &sample) in dst.iter_mut().zip(src) {
            *sum += sample * gain;
        }
    }

    pub fn finish(dst: &mut Frame) {
        for s in dst {
            *s = if s.is_finite() { s.clamp(-1., 1.) } else { 0. };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FRAME_SAMPLES;
    #[test]
    fn mute_gain_and_final_saturation() {
        let mut m = Mixer::default();
        let a = Uid([1; 32]);
        let b = Uid([2; 32]);
        let mut dst = [0.; FRAME_SAMPLES];
        m.set(
            a,
            Level {
                percent: 240,
                muted: false,
            },
        );
        m.set(
            b,
            Level {
                percent: 100,
                muted: true,
            },
        );
        m.add(a, &[0.75; FRAME_SAMPLES], &mut dst);
        m.add(b, &[-1.; FRAME_SAMPLES], &mut dst);
        assert_eq!(dst[0], 1.5);
        m.set(b, Level::default());
        m.add(b, &[-0.75; FRAME_SAMPLES], &mut dst);
        dst[1] = -3.;
        Mixer::finish(&mut dst);
        assert_eq!(&dst[..2], &[0.75, -1.]);
    }
}
