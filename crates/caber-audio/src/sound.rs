use crate::{Frame, SAMPLE_RATE};
use std::f32::consts::TAU;

const MAX_VOICES: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sound {
    Connect,
    Disconnect,
    Join,
    Leave,
    Poke,
    Mute,
    Unmute,
    Message,
    Error,
}

// Each note is (frequency in Hz, duration in ms).
type Note = (f32, u32);

impl Sound {
    fn notes(self) -> &'static [Note] {
        match self {
            Self::Connect => &[(392.0, 70), (587.3, 70), (740.0, 170)],
            Self::Disconnect => &[(659.3, 80), (493.9, 90), (293.7, 180)],
            Self::Join => &[(523.3, 50), (784.0, 110)],
            Self::Leave => &[(698.5, 50), (440.0, 110)],
            Self::Poke => &[(880.0, 65), (1174.7, 125), (880.0, 60), (1318.5, 160)],
            Self::Mute => &[(370.0, 45), (246.9, 85)],
            Self::Unmute => &[(329.6, 45), (493.9, 85)],
            Self::Message => &[(987.8, 50), (1244.5, 145)],
            Self::Error => &[(220.0, 125), (207.7, 185)],
        }
    }
}

struct Voice {
    notes: &'static [Note],
    offset: u32,
}

impl Voice {
    fn mix(&mut self, dst: &mut Frame) {
        for sample in dst {
            let Some(&(hz, ms)) = self.notes.first() else {
                break;
            };
            let length = ms * SAMPLE_RATE / 1000;
            let t = self.offset as f32 / SAMPLE_RATE as f32;
            let phase = TAU * hz * t;
            let attack = (t / 0.004).min(1.0);
            let decay = 1.0 - self.offset as f32 / length as f32;
            let tone = phase.sin() + 0.18 * (phase * 2.01).sin();
            *sample += 0.15 * attack * decay * decay * tone;
            self.offset += 1;
            if self.offset == length {
                self.notes = &self.notes[1..];
                self.offset = 0;
            }
        }
    }
}

pub struct Soundpack {
    voices: Vec<Voice>,
}

impl Default for Soundpack {
    fn default() -> Self {
        Self {
            voices: Vec::with_capacity(MAX_VOICES),
        }
    }
}

impl Soundpack {
    /// Start a cue, replacing the oldest if all four voices are active.
    pub fn play(&mut self, sound: Sound) {
        if self.voices.len() == MAX_VOICES {
            self.voices.remove(0);
        }
        self.voices.push(Voice {
            notes: sound.notes(),
            offset: 0,
        });
    }

    /// Add cues to the existing signal. The final mixer handles limiting.
    pub fn mix(&mut self, dst: &mut Frame) {
        self.voices.retain_mut(|voice| {
            voice.mix(dst);
            !voice.notes.is_empty()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cues_are_distinct_finite_and_end_in_silence() {
        let mut pack = Soundpack::default();
        let mut clips = Vec::new();
        for sound in [
            Sound::Connect,
            Sound::Disconnect,
            Sound::Join,
            Sound::Leave,
            Sound::Poke,
            Sound::Mute,
            Sound::Unmute,
            Sound::Message,
            Sound::Error,
        ] {
            pack.play(sound);
            let mut clip = Vec::new();
            for _ in 0..30 {
                let mut frame = [0.0; 960];
                pack.mix(&mut frame);
                clip.extend(frame);
            }
            assert!(clip.iter().all(|x| x.abs() <= 0.25));
            assert!(clip.iter().any(|x| x.abs() > 0.05));
            assert_eq!(&clip[clip.len() - 960..], &[0.0; 960]);
            assert!(!clips.contains(&clip));
            clips.push(clip);
        }
    }

    #[test]
    fn mixes_additively_and_evicts_oldest() {
        let mut pack = Soundpack::default();
        let mut single = Soundpack::default();
        single.play(Sound::Join);
        pack.play(Sound::Leave);
        for _ in 0..MAX_VOICES {
            pack.play(Sound::Join);
        }
        let mut cue = [0.0; 960];
        let mut dst = [0.75; 960];
        single.mix(&mut cue);
        pack.mix(&mut dst);
        for (sample, tone) in dst.into_iter().zip(cue) {
            assert!((sample - (0.75 + MAX_VOICES as f32 * tone)).abs() < 1e-6);
        }
    }
}
