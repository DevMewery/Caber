# Caber benchmarks

## Android 12 emulator

Pixel 4 AVD, API 31 Google APIs x86_64, ARM64 APK via `libndk_translation`,
1080×2280, SwiftShader. With 0.1.0 idle on Connect, `adb shell dumpsys meminfo
dev.mewery.caber` reported 76,368 KiB PSS and 153,592 KiB RSS. Ten one-second
`top` intervals after the initial sample showed 0.0% at displayed precision.
The emulator includes translation and software graphics costs. These figures
do not estimate physical phone battery use or native ARM64 memory consumption.

The native x86_64 0.1.1 candidate `a9ab288` connected to a local Caber
server at `10.0.2.2:19237`. Listen-only chat used 39,941 KiB PSS. With
microphone permission, AAudio input and output started successfully and
PTT used 46,683 KiB PSS. While receiving a 617 Hz test tone from a Linux
peer, `top` reported 88–91% of one core over five intervals, versus 3% at
connected idle. The release therefore updates speaker indicators on state
changes rather than redrawing the entire window for every Opus frame.

## Published v0.1.0 — connected GUI and server

Both binaries came from [Caber-0.1.0-linux-x64.zip](https://github.com/DevMewery/Caber/releases/download/v0.1.0/Caber-0.1.0-linux-x64.zip).
The local ZIP matched GitHub's SHA-256:
`7bd095cc15e5647d8f0c898f19ef40a79ba8ba154fe22d03592fa31b3103dca0`.
The client included TeamSpeak 3 support; these sessions used the Caber protocol.

| Process | Run | Idle CPU (% of one core) | Idle RSS (KiB) | F8 CPU (% of one core) | F8 RSS (KiB) |
|---|---:|---:|---:|---:|---:|
| GUI | 1 | 4.20 | 27456 | 10.86 | 27788 |
| Server | 1 | 0.85 | 7308 | 1.87 | 7312 |
| GUI | 2 | 5.00 | 27568 | 11.07 | 27976 |
| Server | 2 | 0.95 | 7320 | 1.93 | 7328 |

Each run used fresh profiles on an Intel Core i5-13500H, a private Xvfb
display (1280×900×24, 1080×710 GUI), and isolated PipeWire 1.6.12 with
`pipewire-pulse` and `wireplumber -p policy`. The only source was the 48 kHz
`svbench.monitor` null-sink monitor. F8 transmitted silence. Both clients
joined the Lobby of a `clan` server bound to `127.0.0.1:39671`. The second
client used `--cli --no-audio --no-desktop` and was excluded from the figures.

After 5 s of GUI warm-up, both processes were sampled together for 20 s idle
and 15 s with F8 held, starting 1 s after keydown. CPU and RSS used the
`/proc` method below. In both runs the GUI showed **Connected**, switched to
**Speaking…**, and reported outgoing traffic rising from 8 KB to 100 KB.
A trial where the CLI peer captured F8 was excluded.

## Earlier optimization comparison

Comparison of release builds before and after optimization. Rust 1.100, Xvfb
1280×900×24, client window 1125×740, baseline rendering via Mesa llvmpipe. Local
server with the `clan` preset and two participants (the second running the
Windows client under Wine). Isolated PipeWire 1.6.12 with `pipewire-pulse`,
virtual sink `svbench` and its monitor at 48 kHz, with no physical microphone.
PTT transmits silence through the standard RNNoise and Opus pipeline. CPU is
percentage of a single core; RSS is in KiB. Only the client process is measured.

| Build | CPU, idle | RSS | CPU, F8 | RSS |
|---|---:|---:|---:|---:|
| Baseline, run 1 | 7.15 | 181320 | 8.867 | 181704 |
| Baseline, run 2 | 7.40 | 181160 | 9.40 | 181664 |
| New GUI & DSP, before PulseAudio optimization | 6.00 | 26084 | 8.20 | 26560 |
| Final, run 1 | 2.25 | 25572 | 4.20 | 25932 |
| Final, run 2 | 2.20 | 25852 | 4.133 | 26212 |

An initial attempt that reused an occupied Identity and hit a `Conflict` error
was discarded; all recorded runs used separate profiles. Connection and
transmission state were verified via the window state and speaking indicator.

### Reproducing the earlier comparison

Build each version with `./build.sh linux`. Inside an isolated graphical and
audio session with a running server and second client:

```sh
pactl load-module module-null-sink sink_name=svbench rate=48000
env -u WAYLAND_DISPLAY LIBGL_ALWAYS_SOFTWARE=1 \
  XDG_CONFIG_HOME="$PROFILE/config" XDG_DATA_HOME="$PROFILE/data" \
  "$BIN" --gui 127.0.0.1:29987 --cert "$ROOT/cert.der" --nick Merlin \
  --input pulseaudio:svbench.monitor --output pulseaudio:svbench
```

`PROFILE` is a dedicated directory per variant, `BIN` is the path to the client
binary, and `ROOT` is the test server directory. After 4 s of warm-up, measure
20 s idle, then run `xdotool keydown F8`, wait 1 s, measure another 15 s, and run
`xdotool keyup F8`. CPU = 100 × delta of fields 14 + 15 in `/proc/PID/stat` /
`getconf CLK_TCK` / elapsed monotonic seconds. RSS is the `Rss` line from
`/proc/PID/smaps_rollup` at the end of each interval. Results apply specifically
to this setup—not to physical speech, hardware OpenGL, WASAPI, or all supported
sound servers.
