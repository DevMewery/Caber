# Caber — Headless Server

Building the server requires only Rust 1.85+ and a system C toolchain.
SQLite is embedded. Building `-p caber-server` does not compile CPAL or any GUI
crates.

```sh
cargo build --locked --release -p caber-server
./target/release/caber-server init --root ./my-server --name "Night Raid" --preset clan --slots 32
./target/release/caber-server run --root ./my-server
```

On Windows, run `.\target\release\caber-server.exe` with the same arguments.
Without `--root`, `servers/default` inside the user's Caber data directory is
used. `init` accepts only an empty or non-existent directory. Save the printed
**First admin privilege key**: it is one-time use and only its hash is stored in
the database. Clients verify the server certificate by the BLAKE3 hash of its DER
encoding. When used as a trusted root, the certificate's name is `localhost`; the
actual connection address can be specified separately.

`init` options: `--name`, `--welcome`, `--slots 8..1024`, `--port 9987`,
`--bind 0.0.0.0`, `--admin-port 0`, `--preset clan|friends|esports|empty`,
`--password-stdin` (single line), `--upnp` (persist setting for the manager).
Clients only need **UDP 9987** or your chosen port. Admin IPC listens on
`127.0.0.1` with an OS-assigned TCP port by default. Stop via Ctrl+C, SIGTERM on
Unix, or IPC. Port changes take effect on restart.

## Profile Contents

| Path | Purpose |
|---|---|
| `config.toml` | Server settings, Argon2id password hash, file quota |
| `cert.der`, `key.der` | Self-signed certificate and PKCS#8 private key |
| `admin.key`, `admin.addr` | IPC secret (32 bytes) and running process address |
| `profile.lock` | Exclusive directory lock |
| `server.db` | SQLite: transactional postcard catalog with channels, groups, icons, memberships, keys, bans, and file metadata |
| `files/<id>` | BLAKE3-verified files; client filenames are never used as paths |
| `snapshots/<id>/` | Consistent snapshots for packaging by the manager |

`storage::init`, `storage::load_config`, and `admin::request` are exposed as a
Rust API. The manager reads `admin.addr` as a `SocketAddr` and loads the secret
via `AdminKey::new`. Commands and wire format are defined in
`caber-proto/src/admin.rs` and `PROTOCOL.md`. `PrepareBackup` returns a
subdirectory ID. Snapshots include secrets and must be protected with the same
permissions as the profile directory.

For the manager: `Command::Configure` accepts the complete `Settings` struct and
`PasswordChange::{Keep,Remove,Set}`. `Restart` is acknowledged first on the
current IPC connection; the CLI then releases sockets and reopens the profile.
When `admin_port = 0`, re-read `admin.addr` and verify `Status` with the same
key—a newly written `admin.addr` alone does not guarantee the process is ready.
`Logs { after: 0 }` returns up to the last 512 lines; pass the returned `cursor`
in subsequent `after` calls. The cursor resets on restart. `cpu_millicores = 1000`
represents one fully utilized CPU core; traffic counters report UDP bytes.

## v1 Rules

- Lobby is channel 1, the default Guest group is 1, and administrators are group 2.
  Newly created channels and groups receive a free numeric ID proposed by the
  client; conflicts are rejected. `SaveGroup` creates or updates a group.
- Moving channels clears temporary Grant Talk. Temporary channels are created
  with automatic join and deleted when the last participant leaves, provided they
  have no subchannels. Semi-permanent channels persist until server restart.
- Participant info is visible according to Subscribe permissions. A Join password
  alone does not hide participants—set a Subscribe threshold for that.
- Up to 16 whisper lists per connection. Whispering to another channel requires
  visibility, Join, and Talk permissions; whispers do not cross into
  password-protected channels. Routes are recalculated when permissions or
  membership change. Forwarding shares a `Bytes` buffer and does not decode Opus.
- Files are scoped to the current channel. Defaults: 1 GiB quota, up to 1024
  files per channel and 4096 per profile, up to 4 concurrent transfers per client
  and 32 per server. Control stream priority is +10; download priority is −10.
  Clients should also assign low priority to upload streams.
- Network transport uses Quinn's standard UDP socket adapter. If Windows rejects
  extended socket options (Winsock 10042/10045), `wire::endpoint` falls back to
  Tokio UDP without ECN or offload. TLS verification, authentication, encryption,
  QUIC Streams, and Datagrams remain mandatory in both modes.

```sh
cargo test --locked -p caber-server
cargo test --locked -p caber-server --test live -- --nocapture
```
