# Caber 0.1.0 Benchmarks — Linux x86_64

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

## Reproducing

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
