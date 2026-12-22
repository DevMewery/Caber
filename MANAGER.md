# Caber — Server Manager

Extract the release into a permanent folder. `caber-server-manager` looks for
`caber-server` in the same directory (both with `.exe` on Windows). You can
override the server binary path with the `CABER_SERVER_BIN` environment variable.

## Desktop

Launch the manager without arguments. In the wizard, specify a new or empty
folder, server name, welcome message, UDP port, slot count, and an optional
password. Presets add permanent channels, `[cspacer]` dividers, and Opus
profiles: Voice at 64 kbps and Music at 128 kbps. An empty server contains only
Lobby.

Save the initial one-time ServerAdmin key. Once you close the dialog, its text
cannot be recovered. You can issue new keys for any existing group on the **Keys**
tab. Regular users do not need an admin key to connect—share the server address
with them and send the password separately if one is set.

Each profile lives in its own folder. To run multiple profiles simultaneously,
assign distinct UDP ports. Closing the manager leaves running servers active.
**Start** waits for an authenticated IPC response; **Stop** requests a graceful
shutdown; **Restart** waits for the new IPC address. Check `server.log` inside
the profile folder for startup errors. **Live** shows up to the last 512 log
lines, process memory, CPU usage (100% per core), traffic, and connected users.
UID bans are permanent. **Grant Server Admin** takes effect immediately.

In **Settings**, you can update the name, welcome message, slots, port, UPnP,
and password. Leaving the password blank preserves the existing one; select
**Remove Password** to clear it. Click **Restart** after changing the port. To
manually edit `bind`, `admin_port`, or `quota_bytes`, stop the server, edit
`config.toml`, and reload settings from disk.

## SSH / CLI

Passing `--cli` without a subcommand opens a text menu. In the Linux VPS build,
the menu also opens when launched without arguments. Bash example:

```bash
M=./caber-server-manager
ROOT="$HOME/servers/clan"
"$M" --cli init --root "$ROOT"
"$M" --cli start --root "$ROOT"
"$M" --cli status --root "$ROOT"
"$M" --cli configure --root "$ROOT" --slots 64 --port 9988
"$M" --cli restart --root "$ROOT"
"$M" --cli logs --root "$ROOT" --follow
```

For non-interactive creation: `init --yes --preset friends --name Friends
--port 9987 --slots 32`. Other presets: `clan`, `esports`, `empty`. Pass a
password on a single line with `--password-stdin`. Without UPnP, the first
privilege key is printed on its own line to stdout—avoid writing it to shared logs.

Additional commands after `--cli --root "$ROOT"`:

| Command | Action |
|---|---|
| `profiles`, `add`, `remove` | List, register, or unregister profiles without deleting data |
| `key --group 2` | Generate a new ServerAdmin key; change the ID for other groups |
| `kick 7 --reason "Spam"`, `ban 7`, `grant-admin 7` | Session ID from `status` |
| `network`, `network --map`, `unmap` | Check addresses, create or remove UPnP UDP port mapping |
| `unit`, `install`, `uninstall` | View, enable, or disable autostart |
| `firewall` | Print Linux firewall commands or add a Windows firewall rule |
| `stop` | Graceful shutdown |

Without `--root`, `servers/default` inside the Caber data directory is used.
The profile list is stored in `manager.toml` in the configuration directory. On
Linux, these are `$XDG_DATA_HOME/caber` and `$XDG_CONFIG_HOME/caber` (typically
`~/.local/share/caber` and `~/.config/caber`); on Windows, `%APPDATA%\Caber`.

## Networking and Autostart

The manager discovers IPv4 addresses via the LAN route, UPnP IGD, and—if no
external address is returned—STUN (`stun.cloudflare.com:3478`). If no WAN address
is available, it falls back to LAN. Having a public address does not guarantee
reachability from the internet: behind CGNAT you may need a public IP from your ISP.

UPnP must be enabled explicitly. The manager checks for an existing router
mapping before modifying it. Mappings are permanent: remove the old mapping with
`unmap` before changing ports. For manual port forwarding, forward inbound UDP to
the server's LAN address and port. Do not expose the local Admin IPC TCP port.

On Linux, `install` writes and enables a user systemd unit for future logins. To
start it immediately, run `systemctl --user start NAME.service` using the unit
name printed during installation. On a VPS, `loginctl enable-linger "$USER"` may
be needed so the service starts without an active login session. The unit runs
the server directly, so configure permanent port forwarding in advance. The
`firewall` command prints commands for both `ufw` and `firewalld`; run only the
one matching your system.

On Windows, autostart is registered under `HKCU\Software\Microsoft\Windows\
CurrentVersion\Run`. The `firewall` command requires administrator privileges and
invokes `netsh advfirewall`. Before moving binaries or a profile directory,
disable autostart and re-enable it afterward.

## Backups

```bash
"$M" --cli export --root "$ROOT" "$HOME/clan.caberbak"
"$M" --cli import --root "$HOME/servers/restored" "$HOME/clan.caberbak"
```

Specify a new output file and a new destination directory inside existing parent
directories. A running server creates a consistent snapshot over IPC; for a
stopped server, an exclusive lock and SQLite Backup are used. The archive
includes the database with group icons, channel files, configuration,
certificate, and private keys. Backups are unencrypted—protect them like private
keys and restore only from trusted sources. Structure, TLS, and checksum
validation do not authenticate the archive's author. Limits: 4096 channel files,
64 GiB total, 256 MiB for the database. Import validates contents in a temporary
folder and publishes the result without overwriting existing files. The restored
copy inherits the original's keys and port.

## Building from the Workspace Root

```bash
cargo build --locked --release -p caber-server -p caber-server-manager
cargo build --locked --release --no-default-features -p caber-server-manager --target-dir target/vps
```

For the second command, copy `caber-server` from `target/release` next to
`target/vps/release/caber-server-manager`. The desktop build uses egui with a
window buffer (or eframe/OpenGL with `CABER_RENDERER=gl`) and supports X11 and
Wayland. On a VPS, the manager built without default features requires no
graphics libraries.
