//! Native-rate CPAL I/O. Only the worker side of each ring leaves this module.

use std::sync::{
    Arc,
    atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
};

use cpal::{
    BufferSize, Device, Error, ErrorKind, FromSample, Sample, SampleFormat, SizedSample, Stream,
    StreamConfig, SupportedBufferSize, SupportedStreamConfig, SupportedStreamConfigRange,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
pub use cpal::{DeviceId, HostId};
use rtrb::{Consumer, Producer, RingBuffer};

/// `None` selects the system default endpoint. IDs imply their host.
#[derive(Clone, Debug, Default)]
pub struct DeviceOptions {
    pub host: Option<HostId>,
    pub input_id: Option<DeviceId>,
    pub output_id: Option<DeviceId>,
}

#[derive(Debug, thiserror::Error)]
pub enum DeviceError {
    #[error("input and output IDs must belong to the same selected host")]
    HostMismatch,
    #[error("audio enumeration failed: {0}")]
    Enumeration(#[from] Error),
    #[error("could not start audio: {0}")]
    Open(String),
}

#[derive(Debug, Clone)]
pub struct DeviceInfo {
    pub id: DeviceId,
    pub name: String,
    pub input: bool,
    pub output: bool,
}

/// Runtime-available hosts, in CPAL's platform order.
pub fn hosts() -> Vec<HostId> {
    cpal::available_hosts()
}

/// IDs round-trip via `Display` and `FromStr`. Query formats only on demand:
/// ALSA may need to open the PCM just to report its capabilities.
pub fn list_devices(host: HostId) -> Result<Vec<DeviceInfo>, DeviceError> {
    cpal::host_from_id(host)?
        .devices()?
        .map(|device| {
            let id = device.id()?;
            let name = device
                .description()
                .map(|d| d.name().to_owned())
                .unwrap_or_else(|_| id.to_string());
            Ok(DeviceInfo {
                id,
                name,
                input: device.supports_input(),
                output: device.supports_output(),
            })
        })
        .collect()
}

#[derive(Clone, Copy, Debug)]
pub enum Direction {
    Input,
    Output,
}

/// Advertised PCM formats, channels, rates and buffer ranges for one endpoint.
pub fn supported_configs(
    id: &DeviceId,
    direction: Direction,
) -> Result<Vec<SupportedStreamConfigRange>, DeviceError> {
    let device = cpal::host_from_id(id.host())?
        .device_by_id(id)
        .ok_or_else(|| Error::new(ErrorKind::DeviceNotAvailable))?;
    let pcm = |c: &SupportedStreamConfigRange| !c.sample_format().is_dsd();
    Ok(match direction {
        Direction::Input => device.supported_input_configs()?.filter(pcm).collect(),
        Direction::Output => device.supported_output_configs()?.filter(pcm).collect(),
    })
}

pub struct Devices {
    pub input: Consumer<f32>,
    pub output: Producer<f32>,
    pub input_rate: u32,
    pub output_rate: u32,
    pub streams: Streams,
}

/// Keep alive for the entire call. Dropping this stops all open streams.
pub struct Streams {
    _input: Option<Stream>,
    _output: Stream,
    pub host: HostId,
    pub stats: Arc<StreamStats>,
}

#[derive(Default, Debug)]
pub struct StreamStats {
    /// Largest actual callback quantum in native mono frames.
    pub output_quantum: AtomicUsize,
    /// Asynchronous CPAL errors, both directions combined.
    pub errors: AtomicU64,
    /// Number of discarded capture frames.
    pub overruns: AtomicU64,
    /// Number of playback frames replaced with silence.
    pub underruns: AtomicU64,
}

fn candidates(options: &DeviceOptions) -> Result<Vec<HostId>, DeviceError> {
    let mut selected = options.host;
    for id in [&options.input_id, &options.output_id]
        .into_iter()
        .flatten()
    {
        if selected.is_some_and(|host| host != id.host()) {
            return Err(DeviceError::HostMismatch);
        }
        selected = Some(id.host());
    }
    if let Some(host) = selected {
        return Ok(vec![host]);
    }
    #[cfg(target_os = "linux")]
    return Ok(vec![HostId::PipeWire, HostId::PulseAudio, HostId::Alsa]);
    #[cfg(target_os = "windows")]
    return Ok(vec![HostId::Wasapi]);
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    Ok(hosts())
}

/// CPAL 0.18.2 uses shared-mode WASAPI. Retry the entire pair on the
/// next Linux backend if discovery, configuration, build or play fails.
pub fn open(options: &DeviceOptions) -> Result<Devices, DeviceError> {
    open_devices(options, true)
}

pub(crate) fn open_playback(options: &DeviceOptions) -> Result<Devices, DeviceError> {
    let output_only = DeviceOptions {
        input_id: None,
        ..options.clone()
    };
    open_devices(&output_only, false)
}

fn open_devices(options: &DeviceOptions, capture: bool) -> Result<Devices, DeviceError> {
    let mut failures = Vec::new();
    for host in candidates(options)? {
        match open_on_host(host, options, capture) {
            Ok(devices) => return Ok(devices),
            Err(error) => failures.push(format!("{}: {error}", host.name())),
        }
    }
    Err(DeviceError::Open(failures.join("; ")))
}

fn open_on_host(id: HostId, options: &DeviceOptions, capture: bool) -> Result<Devices, String> {
    let host = cpal::host_from_id(id).map_err(|e| e.to_string())?;
    let output = match &options.output_id {
        Some(id) => host.device_by_id(id).filter(DeviceTrait::supports_output),
        None => host.default_output_device(),
    }
    .ok_or_else(|| format!("output unavailable: {:?}", options.output_id))?;

    let stats = Arc::new(StreamStats::default());
    let (input_stream, input, input_rate) = if capture {
        let input = match &options.input_id {
            Some(id) => host.device_by_id(id).filter(DeviceTrait::supports_input),
            None => host.default_input_device(),
        }
        .ok_or_else(|| format!("input unavailable: {:?}", options.input_id))?;
        let ((stream, rx), rate) = negotiate(
            input.default_input_config().ok(),
            || input.supported_input_configs().map(Iterator::collect),
            |config, format| pcm!(format, start_input, &input, config, &stats),
        )
        .map_err(|e| format!("input: {e}"))?;
        (Some(stream), rx, rate)
    } else {
        // A disconnected input stays empty even if controls later enable transmit.
        (None, RingBuffer::new(1).1, crate::SAMPLE_RATE)
    };
    let ((output_stream, output), output_rate) = negotiate(
        output.default_output_config().ok(),
        || output.supported_output_configs().map(Iterator::collect),
        |config, format| pcm!(format, start_output, &output, config, &stats),
    )
    .map_err(|e| format!("output: {e}"))?;
    Ok(Devices {
        input,
        output,
        input_rate,
        output_rate,
        streams: Streams {
            _input: input_stream,
            _output: output_stream,
            host: id,
            stats,
        },
    })
}

// Dispatch once, before entering the callback. DSD is not PCM.
macro_rules! pcm {
    ($fmt:expr, $start:ident, $($arg:expr),+) => {
        match $fmt {
            SampleFormat::F32 => $start::<f32>($($arg),+),
            SampleFormat::F64 => $start::<f64>($($arg),+),
            SampleFormat::I8 => $start::<i8>($($arg),+),
            SampleFormat::I16 => $start::<i16>($($arg),+),
            SampleFormat::I24 => $start::<cpal::I24>($($arg),+),
            SampleFormat::I32 => $start::<i32>($($arg),+),
            SampleFormat::I64 => $start::<i64>($($arg),+),
            SampleFormat::U8 => $start::<u8>($($arg),+),
            SampleFormat::U16 => $start::<u16>($($arg),+),
            SampleFormat::U24 => $start::<cpal::U24>($($arg),+),
            SampleFormat::U32 => $start::<u32>($($arg),+),
            SampleFormat::U64 => $start::<u64>($($arg),+),
            _ => Err(Error::new(ErrorKind::UnsupportedConfig)),
        }
    };
}
use pcm;

fn negotiate<T>(
    default: Option<SupportedStreamConfig>,
    supported: impl FnOnce() -> Result<Vec<SupportedStreamConfigRange>, Error>,
    mut start: impl FnMut(StreamConfig, SampleFormat) -> Result<T, Error>,
) -> Result<(T, u32), Error> {
    let native = default.map(|c| c.sample_rate()).unwrap_or(48000);
    let mut last = Error::new(ErrorKind::UnsupportedConfig);
    let mut attempt = |candidate: SupportedStreamConfig| {
        let mut config = candidate.config();
        let rate = config.sample_rate;
        if config.channels == 0
            || !(8000..=768000).contains(&rate)
            || candidate.sample_format().is_dsd()
        {
            return Ok(None);
        }
        // Request ~3 ms on desktop; on Android let AAudio choose its native burst size
        // first to avoid hardware burst mismatches and crackling.
        let target = (rate / 333).max(1);
        let frames = match *candidate.buffer_size() {
            SupportedBufferSize::Range { min, max } if max >= min && max > 0 => {
                target.clamp(min.max(1), max)
            }
            _ => target,
        };
        let sizes = if cfg!(target_os = "android") {
            [BufferSize::Default, BufferSize::Fixed(frames)]
        } else {
            [BufferSize::Fixed(frames), BufferSize::Default]
        };
        for size in sizes {
            config.buffer_size = size;
            match start(config, candidate.sample_format()) {
                Ok(stream) => return Ok(Some((stream, rate))),
                Err(e)
                    if matches!(
                        e.kind(),
                        ErrorKind::DeviceBusy
                            | ErrorKind::DeviceNotAvailable
                            | ErrorKind::HostUnavailable
                            | ErrorKind::PermissionDenied
                            | ErrorKind::ResourceExhausted
                    ) =>
                {
                    return Err(e);
                }
                Err(e) => last = e,
            }
        }
        Ok(None)
    };
    if let Some(stream) = default.map(&mut attempt).transpose()?.flatten() {
        return Ok(stream);
    }
    let mut ranges = supported()?;
    ranges.sort_by(|a, b| b.cmp_default_heuristics(a));
    let mut rates = vec![native, 48000, 44100];
    for range in &ranges {
        rates.extend([range.min_sample_rate(), range.max_sample_rate()]);
    }
    let mut seen = std::collections::HashSet::new();
    for rate in rates.into_iter().filter(|rate| seen.insert(*rate)) {
        for config in ranges
            .iter()
            .filter_map(|r| r.try_with_sample_rate(rate))
            .filter(|c| Some(*c) != default)
        {
            if let Some(stream) = attempt(config)? {
                return Ok(stream);
            }
        }
    }
    Err(last)
}

// Capacity is headroom, not a prefill target. Recreate rings on each build
// attempt because CPAL takes ownership of the callback even on failure.
#[cfg(target_os = "android")]
const RING_FRAMES: usize = 16384;
#[cfg(not(target_os = "android"))]
const RING_FRAMES: usize = 8192;

fn count_errors(stats: &Arc<StreamStats>) -> impl FnMut(Error) + Send + 'static {
    let stats = Arc::clone(stats);
    move |_| {
        stats.errors.fetch_add(1, Relaxed);
    }
}

fn start_input<T: SizedSample>(
    device: &Device,
    config: StreamConfig,
    stats: &Arc<StreamStats>,
) -> Result<(Stream, Consumer<f32>), Error>
where
    f32: FromSample<T>,
{
    let (mut tx, rx) = RingBuffer::new(RING_FRAMES.max(config.sample_rate as usize / 10));
    let channels = usize::from(config.channels);
    let counters = Arc::clone(stats);
    let stream = device.build_input_stream(
        config,
        move |data: &[T], _| capture(data, channels, &mut tx, &counters.overruns),
        count_errors(stats),
        None,
    )?;
    stream.play()?;
    Ok((stream, rx))
}

fn start_output<T: SizedSample + FromSample<f32>>(
    device: &Device,
    config: StreamConfig,
    stats: &Arc<StreamStats>,
) -> Result<(Stream, Producer<f32>), Error> {
    let (tx, mut rx) = RingBuffer::new(RING_FRAMES.max(config.sample_rate as usize / 10));
    let channels = usize::from(config.channels);
    let counters = Arc::clone(stats);
    let stream = device.build_output_stream(
        config,
        move |data: &mut [T], _| {
            counters
                .output_quantum
                .fetch_max(data.len() / channels, Relaxed);
            render(data, channels, &mut rx, &counters.underruns);
        },
        count_errors(stats),
        None,
    )?;
    stream.play()?;
    Ok((stream, tx))
}

fn capture<T: Sample>(data: &[T], channels: usize, tx: &mut Producer<f32>, lost: &AtomicU64)
where
    f32: FromSample<T>,
{
    let mut dropped = 0;
    let gain = 1.0 / channels as f32;
    for frame in data.chunks_exact(channels) {
        let mono = frame.iter().copied().map(f32::from_sample).sum::<f32>() * gain;
        dropped += u64::from(tx.push(mono).is_err());
    }
    if dropped != 0 {
        lost.fetch_add(dropped, Relaxed);
    }
}

fn render<T: Sample + FromSample<f32>>(
    data: &mut [T],
    channels: usize,
    rx: &mut Consumer<f32>,
    lost: &AtomicU64,
) {
    let mut missing = 0;
    for frame in data.chunks_mut(channels) {
        let sample = match rx.pop() {
            Ok(value) if value.is_finite() => {
                // dasp's 24-bit conversion requires [-1, 1).
                T::from_sample(value.clamp(-1.0, 1.0 - f32::EPSILON / 2.0))
            }
            Ok(_) => T::EQUILIBRIUM,
            Err(_) => {
                missing += 1;
                T::EQUILIBRIUM
            }
        };
        frame.fill(sample);
    }
    if missing != 0 {
        lost.fetch_add(missing, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn explicit_ids_pin_backend_and_reject_mismatch() {
        let mut options = DeviceOptions::default();
        assert_eq!(
            candidates(&options).unwrap(),
            [HostId::PipeWire, HostId::PulseAudio, HostId::Alsa]
        );
        options.input_id = Some(DeviceId::new(HostId::PulseAudio, "mic"));
        assert_eq!(candidates(&options).unwrap(), [HostId::PulseAudio]);
        options.output_id = Some(DeviceId::new(HostId::Alsa, "out"));
        assert!(matches!(
            candidates(&options),
            Err(DeviceError::HostMismatch)
        ));
    }

    #[test]
    fn rejected_native_format_keeps_native_rate_before_trying_other_rates() {
        let default =
            SupportedStreamConfig::new(2, 44100, SupportedBufferSize::Unknown, SampleFormat::F32);
        let range = SupportedStreamConfigRange::new(
            2,
            8000,
            96000,
            SupportedBufferSize::Unknown,
            SampleFormat::I16,
        );
        let (_, rate) = negotiate(
            Some(default),
            || Ok(vec![range]),
            |_, fmt| {
                if fmt == SampleFormat::I16 {
                    Ok(())
                } else {
                    Err(ErrorKind::UnsupportedConfig.into())
                }
            },
        )
        .unwrap();
        assert_eq!(rate, 44100);
    }

    #[test]
    fn capture_averages_channels_and_drops_new_frames_when_full() {
        let (mut tx, mut rx) = RingBuffer::new(2);
        let lost = AtomicU64::default();
        capture(&[0_i16, 16384, -32768, 0, 1, 2, 3, 4], 2, &mut tx, &lost);
        assert_eq!(rx.pop(), Ok(0.25));
        assert_eq!(rx.pop(), Ok(-0.5));
        assert_eq!(lost.load(Relaxed), 2);
    }

    #[test]
    fn playback_duplicates_mono_and_inserts_unsigned_silence() {
        let (mut tx, mut rx) = RingBuffer::new(2);
        tx.push(-0.5).unwrap();
        let lost = AtomicU64::default();
        let mut data = [0_u16; 9];
        render(&mut data, 3, &mut rx, &lost);
        assert_eq!(&data[..3], &[16384; 3]);
        assert_eq!(&data[3..], &[32768; 6]);
        assert_eq!(lost.load(Relaxed), 2);
    }

    #[test]
    fn native_rate_and_bounded_buffer_precede_default_buffer() {
        let native = SupportedStreamConfig::new(
            2,
            44100,
            SupportedBufferSize::Range {
                min: 256,
                max: 1024,
            },
            SampleFormat::F32,
        );
        let mut trials = Vec::new();
        let result = negotiate(
            Some(native),
            || unreachable!(),
            |config, _| {
                trials.push(config);
                if config.buffer_size == BufferSize::Default {
                    Ok(())
                } else {
                    Err(Error::new(ErrorKind::UnsupportedConfig))
                }
            },
        );
        assert_eq!(result.unwrap().1, 44100);
        assert_eq!(trials[0].buffer_size, BufferSize::Fixed(256));
        assert_eq!(trials.len(), 2);
    }

    #[test]
    fn missing_default_uses_supported_nonstandard_rate() {
        let range = SupportedStreamConfigRange::new(
            1,
            22050,
            22050,
            SupportedBufferSize::Unknown,
            SampleFormat::I16,
        );
        let (format, rate) = negotiate(None, || Ok(vec![range]), |_, fmt| Ok(fmt)).unwrap();
        assert_eq!((format, rate), (SampleFormat::I16, 22050));
    }
}
