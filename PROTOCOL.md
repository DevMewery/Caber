# Caber — Protocol v1

The workspace includes crates under `crates/*`. Phase 1 implements the
`caber-proto` library with no network runtime or graphics dependencies.

```sh
cargo build --workspace --release --locked
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo fmt --all --check
```

## QUIC, UDP 9987

The control stream is bidirectional. First, 8 bytes are read: ASCII `CB`,
version `01`, family (`1` client, `2` server, `3` file transfer), and a `u32`
big-endian body length. `codec::frame_size::<T>` validates the prefix before
allocating and returns the **total** frame size. The body is postcard-encoded
(up to 64 KiB for control frames, up to 512 bytes for transfer metadata).
`decode` consumes exactly one frame; `take` leaves any trailing bytes.
Field order and enum variant indices are fixed; breaking changes require a new
protocol version. Tests in `tests/wire.rs` pin the wire bytes.

The client opens the first bidirectional stream and sends `Ping(0)`: QUIC does
not expose a stream to the peer until initial data is sent. Instead of `Pong`,
the server replies with `Challenge` containing 32 random one-time bytes. After
verifying the certificate, both sides derive 32 bytes from the TLS exporter using
`identity::TLS_EXPORTER_LABEL` and an empty context. The client signs the
challenge with its local exporter; the server calls `LoginProof::verify` with its
own values and adopts the returned UID. Login and state-mutating commands must
never be processed in 0-RTT. Passwords are sent only inside verified TLS. The
`.caberid` file stores an unencrypted private key; Unix requires owner-only
permissions, while Windows inherits the directory ACL.

After `Welcome`, the server sends `ChannelUpdated`, `GroupUpdated`,
Subscribe-visible `MemberUpdated` entries, and `SnapshotEnd`. Subsequent changes
use the same events. Commands are processed in order, with `Accepted`/`Rejected`
matching the command queue; `Ping` receives `Pong`. The required threshold for an
action is the maximum of the target's and channel's Needed Power. Missing a
permission denies the action. Channel groups apply only within their own channel.
Permissions must be checked against server-stored state, never against proposed
changes.

Each file transfer uses a separate low-priority bidirectional stream:
`Upload`/`Download` → `Ready` or `Rejected` → exactly `size` raw bytes from the
sender → `Complete` or `Rejected` from the receiver after BLAKE3 verification.
The server checks quota and permissions before sending `Ready`. The filename is
for display only; storage paths are derived from the server-assigned ID.

## Voice

Each QUIC DATAGRAM carries a header and a single 20 ms Opus packet.
Multi-byte header fields are big-endian.

| Offset | Size | Field |
|---:|---:|---|
| 0 | 2 | `CB` |
| 2 | 1 | `01` |
| 3 | 1 | `0` — channel, `1` — whisper list |
| 4 | 4 | Sender session ID |
| 8 | 4 | Sequence number (wrapping) |
| 12 | 4 | Sender channel or whisper list ID |
| 16 | 1–1275 | Opus payload |

`voice::parse_from` validates the session ID and returns a borrowed slice.
The server separately verifies membership, Talk Power, and whisper recipients.
Whisper lists are configured ahead of time via `WhisperList`; an empty list
removes the route. The encoder payload limit is `min(1275, max_datagram_size - 16)`.
510 kbps requires room for 1291 bytes of application data; if the path MTU does
not allow it, the bitrate must be lowered. If no datagram space is available,
transmission is disabled.

## Local Admin IPC

Each profile has an independent 32-byte key (`AdminKey::generate_secret`),
stored with owner-only permissions. Over a local socket or loopback, one exchange
per connection with a timeout:

1. The server generates `Challenge::fresh` and sends the 32 `bytes()`.
2. The manager calls `AdminKey::request` and keeps the resulting `Pending`.
3. The server validates `Challenge::accept`, executes the command, and calls
   `Responder::respond`. The manager verifies `Pending::finish`.

Both sides first read a 4-byte big-endian total length, validate it with
`envelope_size::<Command>` or `envelope_size::<Reply>`, and then read the
remaining bytes. The length is followed by a 24-byte nonce, XChaCha20-Poly1305
ciphertext, and a 16-byte tag. The inner frame is a `CB` frame of family 4 or 5.
The request AAD is the challenge; the reply AAD is the request nonce.
Unencrypted `Command` and `Reply` frames are never accepted on the socket.
Starting a stopped server process is performed locally by the manager.
