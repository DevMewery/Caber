//! One DSP thread for all tabs. CPAL streams remain on the opening thread.
use crate::{
    FRAME_SAMPLES, Frame, SAMPLE_RATE, Uid,
    device::{self, DeviceOptions, Devices, Streams},
    engine::{AudioError, Controls, Engine, OpusFrame, Peer},
    mixer::Level,
    resample::Resampler,
    sound::Sound,
};
use caber_proto::packets::Profile;
use rtrb::{Consumer, Producer, RingBuffer};
use std::{
    num::NonZeroU32,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub enum Command {
    Controls(Controls),
    Codec {
        profile: Profile,
        bitrate_kbps: u16,
        max_bytes: usize,
    },
    Volume(Uid, Level),
    Remove(Peer),
    Play(Sound),
}

pub struct Incoming {
    pub peer: Peer,
    pub uid: Uid,
    pub sequence: u32,
    pub arrival: Instant,
    pub frame: OpusFrame,
}

// Keep command and media ordering without allocating a Box for each packet.
#[allow(clippy::large_enum_variant)]
enum Event {
    Command(Command),
    Media(Incoming),
}

pub struct Outgoing {
    pub token: u64,
    pub captured: Instant,
    pub frame: OpusFrame,
}

#[derive(thiserror::Error, Debug)]
pub enum StartError {
    #[error(transparent)]
    Device(#[from] device::DeviceError),
    #[error(transparent)]
    Audio(#[from] AudioError),
    #[error(transparent)]
    Thread(#[from] std::io::Error),
    #[error("invalid device sample rate or too small output ring")]
    Rate,
}

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    db: AtomicU32,
    errors: AtomicU64,
    dropped: AtomicU64,
}

/// Can be moved to a network task independently of the OS streams.
pub struct AudioPort {
    events: Producer<Event>,
    outgoing: Consumer<Outgoing>,
    shared: Arc<Shared>,
}

impl AudioPort {
    /// Full control queues apply backpressure. Retain and retry the returned command.
    pub fn command(&mut self, command: Command) -> Result<(), Command> {
        if self.events.slots() == 0 {
            return Err(command);
        }
        // Single producer: the consumer can only increase available space.
        if let Err(rtrb::PushError::Full(Event::Command(cmd))) =
            self.events.push(Event::Command(command))
        {
            return Err(cmd);
        }
        Ok(())
    }

    pub fn receive(&mut self, packet: Incoming) -> bool {
        if self.events.slots() <= 64 || self.events.push(Event::Media(packet)).is_err() {
            self.shared.dropped.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        true
    }

    /// Never forward frames recorded under an earlier PTT, tab or route.
    pub fn next_frame(&mut self, active_token: u64) -> Option<Outgoing> {
        while let Ok(packet) = self.outgoing.pop() {
            if packet.token == active_token
                && packet.captured.elapsed() < Duration::from_millis(100)
            {
                return Some(packet);
            }
        }
        None
    }

    pub fn dbfs(&self) -> f32 {
        f32::from_bits(self.shared.db.load(Ordering::Relaxed))
    }
    pub fn errors(&self) -> u64 {
        self.shared.errors.load(Ordering::Relaxed)
    }
    pub fn dropped(&self) -> u64 {
        self.shared.dropped.load(Ordering::Relaxed)
    }
}

pub struct RunningAudio {
    pub streams: Streams,
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl Drop for RunningAudio {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            if worker.join().is_err() {
                self.shared.errors.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

impl RunningAudio {
    pub fn is_running(&self) -> bool {
        self.worker
            .as_ref()
            .is_some_and(|handle| !handle.is_finished())
    }
}

pub fn start(
    options: &DeviceOptions,
    profile: Profile,
    bitrate_kbps: u16,
) -> Result<(RunningAudio, AudioPort), StartError> {
    let engine = Engine::new(profile, bitrate_kbps)?;
    spawn(engine, device::open(options)?)
}

/// Start playback without querying or opening a microphone. `input_id` is ignored.
/// The returned port accepts media and commands but never produces outgoing frames.
pub fn start_playback(
    options: &DeviceOptions,
    profile: Profile,
    bitrate_kbps: u16,
) -> Result<(RunningAudio, AudioPort), StartError> {
    let engine = Engine::new(profile, bitrate_kbps)?;
    spawn(engine, device::open_playback(options)?)
}

fn spawn(engine: Engine, devices: Devices) -> Result<(RunningAudio, AudioPort), StartError> {
    let Devices {
        input,
        output,
        input_rate,
        output_rate,
        streams,
        ..
    } = devices;
    let (mut pump, port) = Pump::new(engine, input, output, input_rate, output_rate)?;
    pump.stats = streams.stats.clone();
    let shared = port.shared.clone();
    let worker = thread::Builder::new()
        .name("caber-dsp".into())
        .spawn(move || pump.run())?;
    Ok((
        RunningAudio {
            streams,
            shared,
            worker: Some(worker),
        },
        port,
    ))
}

struct Pump {
    engine: Engine,
    input: Consumer<f32>,
    output: Producer<f32>,
    up: Resampler,
    down: Resampler,
    frame: Frame,
    filled: usize,
    low_water: usize,
    events: Consumer<Event>,
    stats: Arc<device::StreamStats>,
    last_tick: Option<Instant>,
    frame_out: usize,
    outgoing: Producer<Outgoing>,
    shared: Arc<Shared>,
}

impl Pump {
    fn discard_input(&mut self) {
        self.filled = 0;
        self.up.reset();
        let count = self.input.slots();
        if let Ok(chunk) = self.input.read_chunk(count) {
            chunk.commit_all();
        }
    }

    fn new(
        engine: Engine,
        input: Consumer<f32>,
        output: Producer<f32>,
        input_rate: u32,
        output_rate: u32,
    ) -> Result<(Self, AudioPort), StartError> {
        let native_in = NonZeroU32::new(input_rate).ok_or(StartError::Rate)?;
        let native_out = NonZeroU32::new(output_rate).ok_or(StartError::Rate)?;
        let rate = NonZeroU32::new(SAMPLE_RATE).ok_or(StartError::Rate)?;
        // On Android, give the output ring 40 ms of headroom to absorb mobile CPU
        // frequency scaling and AAudio callback jitter without underrunning.
        let low_water = if cfg!(target_os = "android") {
            (output_rate / 25) as usize
        } else {
            (output_rate / 100) as usize
        };
        if output.buffer().capacity() < low_water + output_rate.div_ceil(50) as usize {
            return Err(StartError::Rate);
        }
        let (tx, events) = RingBuffer::new(320);
        let (outgoing, out_rx) = RingBuffer::new(5);
        let shared = Arc::new(Shared {
            db: AtomicU32::new((-120f32).to_bits()),
            ..Shared::default()
        });
        let port = AudioPort {
            events: tx,
            outgoing: out_rx,
            shared: shared.clone(),
        };
        Ok((
            Self {
                engine,
                input,
                output,
                up: Resampler::new(native_in, rate),
                down: Resampler::new(rate, native_out),
                frame: [0.; FRAME_SAMPLES],
                filled: 0,
                low_water,
                events,
                stats: Default::default(),
                last_tick: None,
                frame_out: output_rate.div_ceil(50) as usize,
                outgoing,
                shared,
            },
            port,
        ))
    }

    fn run(mut self) {
        let sleep = if cfg!(target_os = "android") {
            Duration::from_millis(2)
        } else {
            Duration::from_millis(4)
        };
        while !self.shared.stop.load(Ordering::Acquire) && !self.events.is_abandoned() {
            self.tick(Instant::now());
            thread::park_timeout(sleep);
        }
    }

    fn tick(&mut self, now: Instant) {
        let stale = if cfg!(target_os = "android") {
            Duration::from_millis(150)
        } else {
            Duration::from_millis(75)
        };
        if self
            .last_tick
            .replace(now)
            .is_some_and(|t| now.saturating_duration_since(t) > stale)
        {
            self.discard_input();
            self.shared.dropped.fetch_add(1, Ordering::Relaxed);
        }
        for _ in 0..self.events.slots() {
            let command = match self.events.pop() {
                Err(_) => break,
                Ok(Event::Command(c)) => c,
                Ok(Event::Media(p)) => {
                    if self
                        .engine
                        .receive(p.peer, p.uid, p.sequence, p.arrival, p.frame.payload())
                        .is_err()
                    {
                        self.shared.errors.fetch_add(1, Ordering::Relaxed);
                    }
                    continue;
                }
            };
            match command {
                Command::Controls(c) if self.engine.controls() != c => {
                    // Never transmit a partial frame captured before a control transition.
                    self.discard_input();
                    self.engine.set_controls(c);
                    self.shared
                        .db
                        .store(self.engine.level_dbfs().to_bits(), Ordering::Relaxed);
                }
                Command::Controls(_) => (),
                Command::Volume(uid, level) => self.engine.set_level(uid, level),
                Command::Play(sound) => self.engine.play(sound),
                Command::Remove(peer) => self.engine.remove(peer),
                Command::Codec {
                    profile,
                    bitrate_kbps,
                    max_bytes,
                } => {
                    if self
                        .engine
                        .configure(profile, bitrate_kbps, max_bytes)
                        .is_err()
                    {
                        self.shared.errors.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        }
        // Keep playback running, but don't resample a closed microphone.
        let c = self.engine.controls();
        let closed = c.capture.activation == crate::dsp::Activation::PushToTalk && !c.ptt;
        let samples =
            if c.deafen || c.capture.muted || (!c.monitor && (c.transmit.is_none() || closed)) {
                self.discard_input();
                0
            } else {
                self.input.slots()
            };
        for _ in 0..samples {
            let Ok(sample) = self.input.pop() else {
                break;
            };
            self.up.push(sample, |s| {
                self.frame[self.filled] = s;
                self.filled += 1;
                if self.filled == FRAME_SAMPLES {
                    self.filled = 0;
                    match self.engine.capture(&mut self.frame) {
                        Ok(Some((token, frame))) => {
                            if self
                                .outgoing
                                .push(Outgoing {
                                    token,
                                    frame,
                                    captured: now,
                                })
                                .is_err()
                            {
                                self.shared.dropped.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        Ok(None) => (),
                        Err(_) => {
                            self.shared.errors.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    self.shared
                        .db
                        .store(self.engine.level_dbfs().to_bits(), Ordering::Relaxed);
                }
            });
        }
        // Follow the DAC clock rather than accumulating timer drift.
        let capacity = self.output.buffer().capacity();
        let quantum = self.stats.output_quantum.load(Ordering::Relaxed);
        let target = (quantum + self.low_water / 2)
            .max(self.low_water)
            .min(capacity - self.frame_out);
        let queued = capacity - self.output.slots();
        let count = if queued > target {
            0
        } else {
            1 + (target - queued) / self.frame_out
        };
        for _ in 0..count {
            let mut mix = [0.; FRAME_SAMPLES];
            let errors = self.engine.render(now, &mut mix);
            if errors > 0 {
                self.shared
                    .errors
                    .fetch_add(errors as u64, Ordering::Relaxed);
            }
            for sample in mix {
                self.down.push(sample, |s| {
                    if self.output.push(s).is_err() {
                        self.shared.dropped.fetch_add(1, Ordering::Relaxed);
                    }
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::{Activation, CaptureSettings};

    #[test]
    fn disconnected_input_still_plays_incoming_voice() {
        let input = RingBuffer::new(1).1;
        let (output, mut dac) = RingBuffer::new(2048);
        let engine = Engine::new(Profile::Voice, 32).unwrap();
        let (mut pump, mut port) = Pump::new(engine, input, output, SAMPLE_RATE, 44100).unwrap();
        let controls = Controls {
            transmit: Some(7),
            ptt: true,
            ..Default::default()
        };
        assert!(port.command(Command::Controls(controls)).is_ok());
        let mut encoder = crate::codec::Encoder::new(Profile::Voice, 32).unwrap();
        let tone = std::array::from_fn(|i| (i as f32 * 0.06).sin() * 0.5);
        let mut bytes = [0; crate::MAX_OPUS_BYTES];
        let start = Instant::now();
        let mut heard = false;
        for sequence in 0..10 {
            let arrival = start + Duration::from_millis(u64::from(sequence) * 20);
            let len = encoder.encode(&tone, &mut bytes).unwrap();
            assert!(port.receive(Incoming {
                peer: Peer {
                    connection: 1,
                    session: 2,
                },
                uid: Uid([1; 32]),
                sequence,
                arrival,
                frame: OpusFrame::from_payload(&bytes[..len]).unwrap(),
            }));
            pump.tick(arrival);
            while let Ok(sample) = dac.pop() {
                heard |= sample.abs() > 0.01;
            }
            assert!(port.next_frame(7).is_none());
        }
        assert!(heard);
        assert_eq!((port.errors(), port.dropped()), (0, 0));
    }

    #[test]
    fn closed_ptt_discards_audio_before_resampling_and_reopens_cleanly() {
        let (mut mic, input) = RingBuffer::new(2048);
        let (output, _dac) = RingBuffer::new(4096);
        let engine = Engine::new(Profile::Voice, 32).unwrap();
        let (mut pump, mut port) = Pump::new(engine, input, output, 44100, 48000).unwrap();
        let mut c = Controls {
            transmit: Some(5),
            capture: CaptureSettings {
                activation: Activation::PushToTalk,
                denoise: false,
                ..Default::default()
            },
            ..Default::default()
        };
        let now = Instant::now();
        assert!(port.command(Command::Controls(c)).is_ok());
        pump.tick(now);
        for _ in 0..4 {
            for _ in 0..1300 {
                mic.push(1.).unwrap();
            }
            pump.tick(now);
            assert!(port.next_frame(5).is_none());
        }
        c.ptt = true;
        assert!(port.command(Command::Controls(c)).is_ok());
        pump.tick(now);
        for _ in 0..882 {
            mic.push(0.).unwrap();
        }
        pump.tick(now);
        assert!(port.next_frame(5).is_some());
        assert_eq!(port.dbfs(), -120.);
    }

    #[test]
    fn large_dac_quantum_and_disconnected_peer() {
        let (_mic, input) = RingBuffer::new(2048);
        let (output, mut dac) = RingBuffer::new(8192);
        let engine = Engine::new(Profile::Voice, 32).unwrap();
        let (mut pump, mut port) = Pump::new(engine, input, output, 48000, 48000).unwrap();
        let peer = Peer {
            connection: 1,
            session: 2,
        };
        let now = Instant::now();
        assert!(port.receive(Incoming {
            peer,
            uid: Uid([1; 32]),
            sequence: 1,
            arrival: now,
            frame: OpusFrame::from_payload(&[0xf8, 0xff, 0xfe]).unwrap()
        }));
        assert!(port.command(Command::Remove(peer)).is_ok());
        pump.stats.output_quantum.store(1024, Ordering::Relaxed);
        for i in 0..40 {
            pump.tick(now + Duration::from_millis(i * 21));
            for _ in 0..1024 {
                assert!(dac.pop().is_ok());
            }
        }
        assert!(pump.engine.jitter(peer).is_none());
        assert_eq!(port.errors(), 0);
    }

    #[test]
    fn discard_stale_microphone_backlog() {
        let (mut mic, input) = RingBuffer::new(8192);
        let (output, _dac) = RingBuffer::new(8192);
        let engine = Engine::new(Profile::Voice, 32).unwrap();
        let (mut pump, mut port) = Pump::new(engine, input, output, 48000, 48000).unwrap();
        let now = Instant::now();
        let controls = Controls {
            transmit: Some(1),
            capture: CaptureSettings {
                activation: Activation::Continuous,
                denoise: false,
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(port.command(Command::Controls(controls)).is_ok());
        pump.tick(now);
        for _ in 0..7200 {
            mic.push(0.1).unwrap();
        }
        pump.tick(now + Duration::from_millis(150));
        assert!(port.next_frame(1).is_none());
        assert_eq!(port.dropped(), 1);
    }

    #[test]
    fn full_duplex_44100_to_opus_to_32000() {
        let (mut mic, input) = RingBuffer::new(2048);
        let (output, mut headphones) = RingBuffer::new(2048);
        let engine = Engine::new(Profile::Voice, 32).unwrap();
        let (mut pump, mut port) = Pump::new(engine, input, output, 44100, 32000).unwrap();
        let settings = Controls {
            capture: CaptureSettings {
                activation: Activation::Continuous,
                denoise: false,
                ..Default::default()
            },
            transmit: Some(7),
            ..Default::default()
        };
        assert!(port.command(Command::Controls(settings)).is_ok());
        let start = Instant::now();
        pump.tick(start);
        let mut heard = false;
        for i in 0..10 {
            assert_eq!(headphones.slots(), 640);
            while let Ok(x) = headphones.pop() {
                heard |= x.abs() > 0.01;
            }
            for n in 0..882 {
                mic.push((n as f32 * 0.06).sin() * 0.5).unwrap();
            }
            let arrival = start + Duration::from_millis(i * 20);
            pump.tick(arrival);
            let packet = port.next_frame(7).unwrap();
            assert!(port.dbfs() > -20.);
            assert!(port.receive(Incoming {
                peer: Peer {
                    connection: 10,
                    session: 11
                },
                uid: Uid([3; 32]),
                sequence: i as u32,
                arrival,
                frame: packet.frame,
            }));
        }
        assert!(heard);
        assert_eq!((port.errors(), port.dropped()), (0, 0));
    }

    #[test]
    fn test_mode_and_ptt_never_leak_audio() {
        let mut engine = Engine::new(Profile::Voice, 48).unwrap();
        let mut controls = Controls {
            capture: CaptureSettings {
                activation: Activation::PushToTalk,
                denoise: false,
                ..Default::default()
            },
            transmit: Some(1),
            monitor: true,
            ..Default::default()
        };
        engine.set_controls(controls);
        let mut frame = [0.25; FRAME_SAMPLES];
        assert!(engine.capture(&mut frame).unwrap().is_none());
        engine.render(Instant::now(), &mut frame);
        assert_eq!(frame[0], 0.25);
        controls.monitor = false;
        engine.set_controls(controls);
        assert!(engine.capture(&mut frame).unwrap().is_none());
        controls.ptt = true;
        engine.set_controls(controls);
        assert!(engine.capture(&mut frame).unwrap().is_some());
        controls.deafen = true;
        engine.set_controls(controls);
        engine.play(Sound::Poke);
        assert!(engine.capture(&mut frame).unwrap().is_none());
        engine.render(Instant::now(), &mut frame);
        assert_eq!(frame, [0.; FRAME_SAMPLES]);
    }
}
