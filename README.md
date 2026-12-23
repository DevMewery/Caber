<div align="center">

# Caber

**Self-hosted voice communication for teams**

[![CI](https://github.com/DevMewery/Caber/actions/workflows/ci.yml/badge.svg)](https://github.com/DevMewery/Caber/actions/workflows/ci.yml)
![Rust](https://img.shields.io/badge/Rust-2024-333642?style=flat-square&logo=rust)
![Platforms](https://img.shields.io/badge/Windows%20%7C%20Linux-x86__64-2772c2?style=flat-square)
![Voice](https://img.shields.io/badge/Opus-QUIC-5ea88a?style=flat-square)
![Version](https://img.shields.io/badge/version-0.1.1-333642?style=flat-square)

[Quick Start](#quick-start) · [Linux VPS Server](#linux-vps-server) · [Building from Source](#building-from-source) · [Benchmarks](PERFORMANCE.md)

![Caber client: voice channel tree, participants, server details, and chat](Caber.png)

</div>

Run a voice server for friends, a guild, or a work team on your own PC or VPS.
Participants connect via the server address. You control channels, permissions,
and backups, while all data stays on your machine.

## Features

| | |
|---|---|
| **Voice** | Opus, RNNoise noise suppression, push-to-talk or voice activation, whisper, and per-user volume control. |
| **Multiple Servers** | Listen to up to 16 connections simultaneously. Your microphone transmits only to the active tab. |
| **Communication** | Channel tree, public and private chat, file sharing, and bookmarks. |
| **Administration** | Four server presets, groups, permissions, bans, and profile migration via `.caberbak`. |
| **Connection** | Caber QUIC + TLS 1.3 (with certificate fingerprint pinning and Ed25519 identity), plus **TeamSpeak 3** server support via `tsclientlib`. |

All three applications are written in Rust. The client and manager use a native
egui interface. The server can run headless without a desktop environment.
`caber-client` connects to both native Caber servers (QUIC / TLS 1.3) and
existing **TeamSpeak 3** servers (UDP via `tsclientlib`), even side by side in
separate tabs.

## What to Run

| Program | Purpose | Documentation |
|---|---|---|
| `caber-client` | Voice, whisper, chat, files, channels, groups, and moderation | [Client](CLIENT.md) |
| `caber-server-manager` | Profiles, start/stop, settings, keys, statistics, and backups | [Manager](MANAGER.md) |
| `caber-server` | Standalone headless process without GUI or audio devices, with embedded SQLite | [Server](SERVER.md) |

For a desktop PC, choose `windows-x64` or `linux-x64`. For headless Linux,
choose `vps-linux-x64` with the CLI manager or `server-linux-x64` with only
the server. See [archive contents and SHA-256 verification](#archives).

Prebuilt binaries for Windows, Linux, and VPS are available under [**Releases**](https://github.com/DevMewery/Caber/releases/latest) (as well as in **Artifacts** of successful [GitHub Actions](https://github.com/DevMewery/Caber/actions/workflows/ci.yml) runs).

## Quick Start

1. Extract the desktop ZIP archive. Keep the manager and server in the same directory.
   On Windows, run the `.exe` files; on Linux, run `./<program-name>`.
2. Launch `caber-server-manager`. In the setup wizard, choose a new profile folder,
   server name, and preset. For a first run, `friends` on UDP port `9987` works well.
   Save the generated one-time ServerAdmin key, then click **Start**.
3. Open `caber-client`, press **Ctrl+K**, and enter `127.0.0.1:9987` and a nickname.
   Click **Open cert.der** and select the public certificate from the profile folder.
   For remote connections, verify the file's BLAKE3 fingerprint with the administrator
   over an independent channel. Note that this fingerprint is not the archive SHA-256.
4. Click **Connect**. To claim administrator permissions, open
   **Server → Use Privilege Key** and enter your saved key.
   Regular users only need the server address, verified fingerprint, and password
   (if one is set).
5. Double-click a channel to join. Hold **F8** to talk.
   **Ctrl+Shift+M** toggles the microphone, and **Ctrl+Shift+D** toggles audio output.
   Device selection, voice activation, and noise suppression are available in
   **Settings → Audio & Keys**. Testing with two clients requires different Identities.

By default, the client and manager render directly to the window buffer via
`softbuffer`, without an OpenGL context. On hardware-accelerated systems, the
previous eframe mode is available for comparison: `CABER_RENDERER=gl ./caber-client`
or `$env:CABER_RENDERER='gl'` in PowerShell before launching the app.
On Linux, graphics require X11 or Wayland; native file dialogs require XDG Desktop
Portal, and the system tray requires StatusNotifierWatcher. On Wayland, global
shortcuts require the GlobalShortcuts portal. You can launch the client with
`--no-desktop` to disable the tray and global shortcuts, or `--no-audio` to run
without opening audio devices. The `--gui` flag keeps GUI mode when passing a
server address on the command line.

## Linux VPS Server

The `vps-linux-x64` archive includes the server and the text-mode manager. Run
them as a regular user. The following example creates and starts a profile once:

```bash
ROOT="$HOME/servers/friends"
mkdir -p "$HOME/servers"
./caber-server-manager --cli --root "$ROOT" init --yes --preset friends --name Friends --port 9987 --slots 32
./caber-server-manager --cli --root "$ROOT" start
./caber-server-manager --cli --root "$ROOT" status
```

For internet access, allow **inbound UDP 9987** (or your chosen port) in the OS
firewall and your hosting provider's firewall panel. Behind NAT, forward that port
to the server's LAN address. The Admin IPC TCP port remains bound to loopback.
Each running profile must use a distinct UDP port. Closing the manager does not
stop the server. To stop it gracefully:

```bash
./caber-server-manager --cli --root "$ROOT" stop
```

The `server-linux-x64` archive contains only the server and documentation.
When running directly, create a profile with `caber-server init`, then start
`caber-server run` with the same `--root`. Examples, options, and storage layout
are documented in [SERVER.md](SERVER.md).

## Data and Upgrades

| OS | Configuration | Data |
|---|---|---|
| Linux | `$XDG_CONFIG_HOME/caber` or `~/.config/caber` | `$XDG_DATA_HOME/caber` or `~/.local/share/caber` |
| Windows | `%APPDATA%\Caber` | `%APPDATA%\Caber` |

`default.caberid` is the user's private identity key. `client.toml` stores
bookmarks and per-user volume, `audio.toml` stores audio settings, and
`manager.toml` stores the profile list. The default server profile lives at
`servers/default` inside the data directory; `--root` specifies a custom path.

Before upgrading, export the profile via the manager to a new `.caberbak` file,
stop the server, replace all binaries together, and check `status` after starting.
To roll back, restore the previous binaries and import the backup into a new
directory. Backups contain secrets. Among profile files, you may share the public
`cert.der` with users; keep `key.der` and `admin.key` private.
See [backups and autostart](MANAGER.md) for details.

## Building from Source

Rust edition 2024; minimum supported Rust version (MSRV) in the workspace is 1.85.
Use current stable Rust and the provided `Cargo.lock`. The `release` profile
enables fat LTO, a single codegen unit, and symbol stripping. The first Cargo run
downloads dependencies. Rust and a C compiler are required even for the standalone
server. SQLite and Opus are compiled from vendored/crate sources.

### Linux x86_64 GNU

On Ubuntu 24.04 with Rust installed:

```bash
sudo apt-get update
sudo apt-get install -y build-essential cmake pkg-config clang libclang-dev \
  libasound2-dev libpipewire-0.3-dev libspa-0.2-dev libpulse-dev \
  libx11-dev libxkbcommon-dev libwayland-dev libgl1-mesa-dev zip unzip python3
./build.sh
```

Building `server` and `vps` does not require graphics or audio headers.
Install `build-essential`, `zip`, `ca-certificates`, and Rust; archive
verification also requires `unzip` and `python3`. Linux binaries dynamically link
against system glibc. If glibc is incompatible, build on the target OS.

### Windows x64 MSVC

Install Rust via rustup, Visual Studio 2022 Build Tools with "Desktop development
with C++", MSVC x64, and Windows SDK, CMake in `PATH`, and PowerShell 7. Run from
the project root in PowerShell 7:

```powershell
rustup toolchain install stable-x86_64-pc-windows-msvc
rustup override set stable-x86_64-pc-windows-msvc
.\build.ps1
```

The script builds all three executables. In release builds, the client and GUI
manager use the Windows subsystem, while the server remains a console application.

### Cross-compiling Windows from Linux

Alternative path: Rust with the `x86_64-pc-windows-gnullvm` target, CMake, and
[llvm-mingw UCRT](https://github.com/mstorsjo/llvm-mingw/releases) for Linux
x86_64. Use an llvm-mingw archive that includes `libunwind.a` and prepend its
`bin` directory to `PATH`. Example for release 20261215:

```bash
rustup target add x86_64-pc-windows-gnullvm
export PATH="$HOME/llvm-mingw-20261215-ucrt-ubuntu-22.04-x86_64/bin:$PATH"
./build.sh windows
```

The script automatically locates static `libunwind.a` and passes linker flags to
each of the three binaries. Cross-build output goes to `target/cb-cross`.
Desktop Linux builds use `target/x86_64-unknown-linux-gnu/release`, and VPS builds
use `target/vps/x86_64-unknown-linux-gnu/release`. Targets are passed explicitly
so user Cargo settings do not alter archive contents.

### Android arm64-v8a and x86_64

Use the ARM64 APK on modern phones. On x86_64 emulators use the native
`android-x64.apk` instead of ARM translation. To build it locally, install
`rustup target add x86_64-linux-android` and set `CABER_ABI=x86_64`.

On Linux, install stable Rust, JDK 17, Android SDK command-line tools, `zip`,
CMake, Clang, libclang, pkg-config and build-essential. Set `ANDROID_HOME` to
the SDK directory and put `sdkmanager` on `PATH`. From the project root:

```bash
sdkmanager "platforms;android-35" "build-tools;35.0.0" "ndk;28.2.13676358"
rustup target add aarch64-linux-android
cargo install cargo-ndk --locked
./scripts/build-android.sh
```

The script builds Rust and the Java activity for Android 8.0+ (API 26), then
writes a 16 KB-aligned `dist/Caber-<version>-android-arm64-unsigned.apk` and
its SHA-256 checksum. For local testing, sign a copy with your own debug key:

```bash
"$ANDROID_HOME/build-tools/35.0.0/apksigner" sign --ks ~/.android/debug.keystore \
  --out dist/Caber-debug.apk dist/Caber-0.1.1-android-arm64-unsigned.apk
```

Only pushes to `main` produce release-signed APKs in CI. The signing step uses
`CABER_ANDROID_KEYSTORE` (base64 PKCS12, alias `caber`) and `CABER_ANDROID_PASSWORD`
and verifies the signing certificate SHA-256:
`7b608ed6e1500753d7a76ee3f9a48a1bb3aa9861442c652c50210b1292175bc6`.
The 0.1.0 APK used a different key. Back up your data and uninstall it before
installing the new release.

### Archives

The commands below place a ZIP archive and a `*.zip.sha256` checksum file in `dist/`.
Archives are named `Caber-<version>-<variant>.zip`, taking the version from
`[workspace.package]` in `Cargo.toml`.

| Command | Variant | Contents (besides documentation) |
|---|---|---|
| `./build.sh linux` or `./build.sh` | `linux-x64` | Client, server, and GUI manager |
| `.\build.ps1` or `./build.sh windows` | `windows-x64` | All three EXEs |
| `./build.sh vps` | `vps-linux-x64` | Server and headless CLI manager |
| `./build.sh server` | `server-linux-x64` | Server only |
| `./build.sh source` | `source` | Source code, Cargo.lock, scripts, and CI |

On Linux, run `(cd dist && sha256sum -c *.zip.sha256)`. In PowerShell, compare
`Get-FileHash .\dist\*.zip -Algorithm SHA256` against
`Get-Content .\dist\*.zip.sha256`. Archives never include server profile directories.

## Checks and CI

```bash
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo test --locked --no-default-features -p caber-server -p caber-server-manager
./scripts/smoke.sh linux dist/Caber-0.1.1-linux-x64.zip
./scripts/smoke.sh vps dist/Caber-0.1.1-vps-linux-x64.zip
./scripts/smoke.sh server dist/Caber-0.1.1-server-linux-x64.zip
```

Build the corresponding archives before running smoke tests. `smoke.sh` verifies
SHA-256 checksums, extracts the release into a temporary folder, and initializes
a profile on loopback. For packages with the manager, it tests Start, Status,
export, Stop, import, and restart; for desktop Linux, it also tests client login
with certificate verification and bookmark saving. Tests do not require a microphone.

[GitHub Actions](.github/workflows/ci.yml) runs on push, pull request, and manual
dispatch. Jobs build Linux, Windows MSVC, Android and headless Linux, verify server build
dependencies, and upload archives with checksums to **Actions → Artifacts**.

## Architecture

The library crates `caber-proto`, `caber-transport`, `caber-ui`, and `caber-audio`
are separated from the three executables. The manager spawns the server as a
separate process. Control messages and file transfers use separate QUIC streams,
while voice uses QUIC DATAGRAMs with Opus. Connections are secured with TLS 1.3,
and authentication is bound to the client's Ed25519 key. The server routes voice
and enforces permissions. Packet formats and IPC are specified in
[PROTOCOL.md](PROTOCOL.md); audio processing, benchmarks, and examples are covered
in [AUDIO.md](AUDIO.md).
