//! Offline, deterministic 10 s of generated PCM. No microphone or speakers.
use sorcery_audio::{
    FRAME_SAMPLES, SAMPLE_RATE, Uid,
    dsp::{Activation, CaptureSettings},
    engine::{Controls, Engine, Peer},
};
use sorcery_proto::packets::Profile;
use std::time::{Duration, Instant};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let peer = Peer {
        connection: 1,
        session: 1,
    };
    let mut engine = Engine::new(Profile::Voice, 48)?;
    let denoise = std::env::args().any(|arg| arg == "--denoise");
    engine.set_controls(Controls {
        capture: CaptureSettings {
            activation: Activation::Continuous,
            denoise,
            ..Default::default()
        },
        transmit: Some(1),
        ..Default::default()
    });
    let mut pcm = [0.; FRAME_SAMPLES];
    let mut bytes = 0;
    let mut peak = 0f32;
    let start = Instant::now();
    for sequence in 0..500u32 {
        let arrival = start + Duration::from_millis(20 * u64::from(sequence));
        for (i, s) in pcm.iter_mut().enumerate() {
            let t = (sequence as usize * FRAME_SAMPLES + i) as f32 / SAMPLE_RATE as f32;
            *s = 0.3 * (t * 1370. + 10. * (t * 37.).sin()).sin();
        }
        let (_, packet) = engine.capture(&mut pcm)?.ok_or("no frame")?;
        bytes += packet.payload().len();
        if sequence % 50 != 25 {
            engine.receive(peer, Uid([1; 32]), sequence, arrival, packet.payload())?;
        }
        if engine.render(arrival, &mut pcm) != 0 {
            return Err("decode error".into());
        }
        for s in pcm {
            peak = peak.max(s.abs());
        }
    }
    let elapsed = start.elapsed();
    let stats = engine.jitter(peer).ok_or("no decoder")?.stats();
    if stats.concealed != 10 || stats.decoded != 488 || peak == 0. {
        return Err(format!("unexpected playout: {stats:?}, peak={peak}").into());
    }
    println!(
        "{}; denoise={denoise}; 10 s PCM in {elapsed:?}; {bytes} bytes; peak={peak:.3}; {stats:?}",
        audiopus::version()
    );
    Ok(())
}
