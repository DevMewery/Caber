#![forbid(unsafe_code)]

pub use sorcery_proto::{
    identity::Uid,
    voice::{FRAME_SAMPLES, MAX_OPUS_BYTES, SAMPLE_RATE},
};
pub type Frame = [f32; FRAME_SAMPLES];

pub mod codec;
pub mod device;
pub mod dsp;
pub mod engine;
pub mod jitter;
pub mod mixer;
pub mod resample;
pub mod sound;
pub mod worker;
