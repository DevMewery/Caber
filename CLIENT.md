# Caber — Client (Phase 6)

Run `caber-client` or double-click `caber-client.exe`.
The egui interface renders directly to the window buffer; eframe/OpenGL is also
available (`CABER_RENDERER=gl`). On Linux, both X11 and Wayland are supported;
file dialogs require a running XDG Desktop Portal. For chat without audio devices,
launch `caber-client --no-audio`.

## Graphical Client

1. Press **Ctrl+K**, choose the protocol (**Caber (QUIC)** or **TeamSpeak 3**),
   and enter the server address and your nickname. Enter a password if required.
   Provide a bookmark name to save the address, protocol, nickname, and
   fingerprint after a successful login. Passwords are kept in connection memory
   only. Typing `ts3://host:port` or `ts3server://host:port` (or passing `--ts3`
   on the CLI) selects TeamSpeak 3 automatically, using a persistent TS3
   identity stored in `ts3.identity`.
2. Open the public `cert.der` file or enter its BLAKE3 fingerprint. If left blank,
   compare the displayed fingerprint against the one provided by the administrator
   over an independent channel. Confirming starts a new connection. If a server's
   certificate changes, the client displays both fingerprints.
3. Double-click a channel to join or a participant to open a private chat.
   Single-clicking displays details in the right panel. Drag the tree and chat
   borders to resize panels. Chat timestamps are shown in UTC.
4. Right-click a channel to subscribe, create a subchannel, edit, delete, or open
   channel files. Right-clicking a participant provides poke, whisper, stats,
   groups, and moderation actions. Per-user volume in the details panel is saved
   by UID.
5. The **Server** menu provides one-time privilege keys, groups, Power and
   Needed Power settings, bans, and whisper lists. All access decisions are
   enforced by the server; rejections appear in the log above the details panel.
6. The folder icon opens the current channel's files and the transfer queue.
   Choose a new path when downloading. Closing the files window keeps transfers
   active; closing the server tab disconnects the session and cancels transfers.
7. In **Settings → Audio & Keys**, select your audio devices and activation mode,
   then click **Apply**. Settings are saved to `audio.toml` next to `client.toml`.
   To test your microphone, enable local monitoring with headphones. To resume
   transmitting, uncheck monitoring and apply again. Monitoring is not persisted
   across restarts.
8. **Settings → Identity** lets you export your key, generate a new one, or open
   an existing key file. Close all tabs before switching keys. Selection applies
   until exit; to permanently launch with another file, pass `--identity PATH`.

Tabs let you listen to up to 16 servers simultaneously. The microphone transmits
only to the currently selected connected server. Selecting a disconnected tab
stops transmission. Use the system tray icon (when available) to hide the window,
and choose "Show Caber" in the tray menu to restore it. On Wayland, minimizing is
handled by the compositor, and portal-registered shortcuts are managed by the
desktop environment. Closing the main window exits the client.

```bash
./caber-client --gui @home @team
./caber-client --gui 127.0.0.1:9987 --cert ./cert.der --nick Merlin
```

Pass `--cli` for terminal mode. Passing addresses without `--gui` preserves the
legacy terminal mode.

## Connecting from the Terminal

Start the server through the manager. Obtain the public `cert.der` from the
profile folder or an independently verified BLAKE3 hash of that file from the
administrator. `key.der` and `admin.key` are not needed to connect.

```bash
./caber-client 127.0.0.1:9987 --cert ./cert.der --nick Merlin --save home
./caber-client @home
```

On Windows from `cmd.exe`:

```bat
start "" /wait caber-client.exe 127.0.0.1:9987 --cert cert.der --nick Merlin --save home
start "" /wait caber-client.exe @home
```

Without `--cert` or `--pin`, a direct connection prints the received fingerprint
and rejects the connection **before login**. Compare it with `b3sum cert.der` on
the server. On subsequent runs, pass `--pin` with the 64 hex digits. Bookmarks are
saved after a successful login. If the certificate changes, verify the new
fingerprint with a direct connection and re-save the bookmark. For a
password-protected server, add `--password`: input is hidden and the password is
never written to the bookmark.

DNS names, IPv4, and IPv6 (with port: `[::1]:9987`) are supported; the default
port is 9987. Multiple servers: `./caber-client @home @team`. The first connection
in the list is active by default. `/servers` lists connection numbers, and
`/switch 2` selects the active one. If the first server is unreachable, switch
manually. You can listen to all connections, while voice transmits only to the
active one. `/close` disconnects the selected server; `/quit` exits the client.

By default, a persistent Ed25519 Identity is used: `default.caberid` in
`%APPDATA%\Caber` or `${XDG_CONFIG_HOME:-~/.config}/caber`. `client.toml` lives
in the same directory and stores bookmarks and per-UID local volume.
`--identity PATH` selects an existing file; `--export-identity PATH` exports to a
new file. This file is an unencrypted private key. Use separate Identities when
connecting two clients to the same server, otherwise the server returns `Conflict`.

## Voice and Controls

* `--devices` lists available audio devices. Copy full IDs, including the backend
  prefix, into `--input ID --output ID`. Use the same audio subsystem for both
  directions. `--no-audio` starts chat-only mode without opening devices.
* By default, hold F8 to talk. Rebind with `--ptt F9`. Ctrl+Shift+M toggles the
  microphone; Ctrl+Shift+D toggles audio output. Alternatives: `--mode vad`,
  `--mode continuous`, `--no-denoise`.
* On Linux, StatusNotifierItem is used for the tray along with X11 global hotkeys
  or the Wayland GlobalShortcuts portal (requires desktop support). On Windows,
  the native system tray and hotkey registration are used. The tray menu toggles
  audio, microphone, active connection, and exit. `--no-desktop` disables the tray
  and global shortcuts.
* In the terminal: `/mode ptt`, `/ptt on`, `/ptt off`, `/mode vad`, `/vad -42`,
  `/denoise off`, `/mute`, `/deafen`, `/away`. `/monitor on` enables local mic
  loopback without transmitting; `/monitor off` restores the previous mode (use
  headphones). `/volume 3 65` sets 65% volume for session 3 (`0` mutes, max `200`).
* `/whisper user 3`, `/whisper group 2`, or `/whisper channel 4` replaces the
  current whisper route. Wait for `OK` and press PTT again. `/whisper off` returns
  to normal channel transmission. Whisper lists must be re-set after reconnecting.

## Chat, Moderation, and Files

Type `/help` for the command list. `/list` displays channels and visible sessions.
A plain line sends a message to the current channel.

```text
/join 3
/subscribe 4
/msg 2 Private message
/server Hello everyone
/poke 2 Ready?
/info 2
/status
/upload /home/me/voice note.opus
/files
/download 1 /home/me/saved.opus
```

To download a file, specify its actual ID from `/files` and a new local path.
Up to four concurrent transfers are allowed. Data is verified by size and BLAKE3
before a file is published. The recipient chooses the destination path; the
server-side filename is never used as a local path.

`/key KEY` redeems a one-time privilege key. `/kick`, `/ban`, `/bans`, `/unban`,
`/talk`, `/move`, and `/delete` are validated by the server. Commands containing
privilege keys or channel passwords are visible in the interactive input line.

## Embedding and Tests

* `caber-transport` is the shared Quinn adapter and framing layer used by both
  client and server. Release builds of the client have no server dependency.
* `session::Session` verifies pinned fingerprints and WebPKI certificates, signs
  the challenge with the TLS exporter, and processes the initial snapshot and
  incremental updates. `command` accepts a `ClientPacket`; results and events
  arrive via `next`. Partial reads are handled by a dedicated task. `State` keeps
  the last 256 messages, channels, members, groups, and list entries.
* `hub::Hub` manages multiple connections. Call `next()` for events, `tick()`
  every 10 ms to pump voice transmission, and `shutdown().await` before stopping
  Tokio. On network disconnects, reconnects back off from 1 s to 30 s for up to
  eight attempts. Login rejections, fingerprint mismatches, kicks, and bans are
  not retried. Mutating commands are not automatically resent.
* `media::Media` connects a single `AudioPort` to active sessions. `RunningAudio`
  lives on the thread that opened the audio devices. Changing generation, channel,
  route, or PTT state invalidates buffered outbound frames.
* `files::Transfers` opens separate low-priority QUIC streams. Transfers can be
  aborted by cancelling the task; temporary files are removed on Drop.

From the workspace root (build dependencies are listed in `AUDIO.md`):

```bash
cargo build --locked --release -p caber-client
cargo test --locked -p caber-client --test live
```

The live tests spin up a server on loopback with a random port and verify login,
login rejection, private chat, channel and whisper voice with real Opus, file
transfers, kicks, dual tabs, server restart, and UID release.
## Android 0.1.1

Choose ARM64 for phones or x64 for x86_64 emulators (Android 8+). Version 0.1.0 used a
temporary signing key. Before uninstalling it, record your bookmarks and
arrange to recover server privileges: uninstalling clears local identities
and settings. Install 0.1.1 once; future releases use the same signing key.

Allow microphone access for two-way voice. With permission denied you can
still listen and chat. Tap **Enable microphone** to retry or open Android
settings. Audio stops when the activity pauses. Return to the app to resume.
Hold **PTT** on Channels to speak. On Chat, tap the message field and use
**Send** in the system editor to post to the current channel.

## TeamSpeak 3 administration

The desktop client supports channel edits and subscriptions, talk grants,
server group creation, renaming, deletion and online membership changes,
timed bans, ban listing and removal. The server enforces your TS3 permissions.
Use TeamSpeak to edit native group powers, icons and channel permissions.
