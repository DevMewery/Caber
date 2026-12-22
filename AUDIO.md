# Caber — Audio Engine

Build from the workspace root (Rust 1.85+, CMake, C compiler).
On Linux, you need `pkg-config`, `clang`/`libclang`, and headers for ALSA,
PipeWire, SPA, and PulseAudio. On Debian/Ubuntu: `build-essential cmake
pkg-config clang libclang-dev libasound2-dev libpipewire-0.3-dev libspa-0.2-dev
libpulse-dev`. On Windows MSVC, install Visual Studio Build Tools with C++ and
the Windows SDK. `.cargo/config.toml` configures `audiopus_sys` to build bundled
Opus via CMake; do not point `OPUS_LIB_DIR` or `LIBOPUS_LIB_DIR` to an external
build.

```sh
cargo test --locked --workspace
cargo run --locked --release -p caber-audio --example loopback
cargo run --locked --release -p caber-audio --example loopback -- --denoise
cargo run --locked --release -p caber-audio --example mic_test
cargo run --locked --release -p caber-audio --example mic_test -- --monitor
```

`loopback` pushes 500 synthetic frames through encoding, dropping every 50th
packet, decoding, and mixing—without pacing or audio devices. Its wall-clock
time does not reflect client CPU usage. `mic_test` lists devices; `--monitor`
enables local mic monitoring for five seconds (use headphones). You can pass a
backend name from the list after the flag. These are Cargo examples, not release
binaries.

## Integration

1. `worker::start(&DeviceOptions::default(), Profile::Voice, 48)` returns
   `RunningAudio` and `AudioPort`. Keep `RunningAudio` alive for the duration of
   audio playback/capture. Dropping it stops DSP and frees streams; never drop it
   inside a callback. Devices can be enumerated via `device::hosts`,
   `list_devices`, and `supported_configs`. Without an explicit choice, Linux
   tries PipeWire, PulseAudio, then ALSA; Windows uses WASAPI Shared. If a fixed
   buffer size is rejected, the system default is tried, followed by other
   supported formats. If no device is available, `StartError` is returned. After
   a device disconnect, inspect `streams.stats.errors` and reopen the desired pair.
2. `AudioPort` is owned by a single caller (for example, the network task).
   Commands and incoming packets are processed in arrival order. 64 slots are
   reserved for commands; a full queue can be handled by retrying the returned
   command. Overload never blocks CPAL.
3. Transmission is disabled before connecting. Use `Command::Codec` to set the
   profile, bitrate, and available payload size **after** subtracting the header.
   When changing routes, switching tabs, or pressing PTT, assign a new
   `Controls.transmit = Some(token)` via `Command::Controls`. Pull
   `next_frame(token)` only for the currently authorized route. The token is
   strictly local; only `VoiceHeader` and `frame.payload()` go over the wire.
   Set `None` on disconnect. `monitor` mode never transmits microphone audio.
4. Inbound path: `voice::parse`, look up the UID from the authoritative member
   list, wrap with `OpusFrame::from_payload`, and pass to `AudioPort::receive`.
   Use a fresh `Peer.connection` ID on every reconnect. The `u32` sequence number
   must continue monotonically across speech pauses. When a participant leaves,
   send `Command::Remove` and stop feeding packets for that session.
5. `Command::Volume` applies per UID across all tabs. `Command::Play` triggers a
   local notification sound. Level is exposed via `port.dbfs()`, and errors/drops
   via `port.errors()` / `port.dropped()`. For direct embedding in a custom loop,
   `engine::Engine` is available, including `jitter(peer).map(|j| j.stats())`.

## Real-Time Constraints

Audio callbacks perform only PCM conversion, channel downmix/duplication, SPSC
`rtrb` ring-buffer transfers, and atomic updates. The DSP thread gathers 960
samples at 48 kHz, runs RNNoise in 480-sample blocks, computes RMS dBFS and VAD
hysteresis, and encodes Opus. A linear resampler preserves phase across blocks.
Output is paced by DAC consumption.

Per-speaker jitter buffer: 16-packet window, 2–6 frame target delay, up to three
consecutive PLC frames. To reduce latency without clipping speech, shrink
adjustments are applied on the next talkspurt. Up to 128 active decoders
simultaneously; idle decoders are released after 2 seconds (this is not a cap on
connected users). Measuring real CPU/RAM budgets and latency requires target
hardware, drivers, and realistic client workloads.

Linux: `vendor/pulseaudio` contains the source of `pulseaudio` 0.3.2 (MIT,
Colin Marc) from crates.io. In `client/reactor.rs`, the socket read chunk size is
reduced from 1 MiB to 8 KiB; larger messages are reassembled across multiple
reads. Audio frame duration and device parameters are unchanged. Stream state
checks are written without let-chains to preserve Rust 1.85 compatibility.
