//! Streaming mono SRC. Integer phase keeps the long-term ratio exact even
//! when device callbacks split a frame at arbitrary sample boundaries.
use std::num::NonZeroU32;

#[derive(Debug)]
pub struct Resampler {
    step: u64,
    interval: u64,
    next: u64,
    previous: Option<f32>,
}

impl Resampler {
    pub fn reset(&mut self) {
        self.next = self.step;
        self.previous = None;
    }

    pub fn new(input: NonZeroU32, output: NonZeroU32) -> Self {
        let step = u64::from(input.get());
        Self {
            step,
            interval: u64::from(output.get()),
            next: step,
            previous: None,
        }
    }

    pub fn push(&mut self, sample: f32, mut emit: impl FnMut(f32)) {
        let current = if sample.is_finite() {
            sample.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        if self.step == self.interval {
            emit(current);
            return;
        }
        let last = self.previous.replace(current).unwrap_or(current);
        while self.next <= self.interval {
            let t = self.next as f32 / self.interval as f32;
            emit(last + t * (current - last));
            self.next += self.step;
        }
        self.next -= self.interval;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_frame_drift() {
        for rate in [8000u32, 22050, 44100, 48000, 88200, 96000, 192000] {
            let native = rate.try_into().unwrap();
            let opus = 48000u32.try_into().unwrap();
            let mut up = Resampler::new(native, opus);
            let mut down = Resampler::new(opus, native);
            let mut total = 0;
            for i in 0..rate {
                up.push((i as f32 * 0.01).sin(), |x| {
                    down.push(x, |y| {
                        assert!(y.is_finite() && y.abs() <= 1.0);
                        total += 1;
                    })
                });
            }
            assert_eq!(total, rate);
        }
    }

    #[test]
    fn linear_between_samples() {
        let mut r = Resampler::new(24000u32.try_into().unwrap(), 48000u32.try_into().unwrap());
        let mut samples = Vec::new();
        for s in [0., 1., -1., f32::NAN] {
            r.push(s, |x| samples.push(x));
        }
        assert_eq!(samples, [0., 0., 0.5, 1., 0., -1., -0.5, 0.]);
    }
}
