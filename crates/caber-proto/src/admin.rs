//! One authenticated request/response per fresh server challenge.
//! Only the encrypted envelopes are sent over the local socket.
use crate::{
    codec::{self, Error, Packet},
    identity::Uid,
    packets::{Ban, Failure, GroupId, Member, SessionId, label},
};
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub name: String,
    pub welcome: String,
    pub port: u16,
    pub slots: u16,
    pub upnp: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Command {
    Status,
    Logs { after: u64 },
    Kick(SessionId, String),
    Ban(Ban),
    Unban(u64),
    GrantAdmin(Uid),
    IssueKey(GroupId),
    Configure(Settings, crate::packets::PasswordChange),
    PrepareBackup,
    Shutdown,
    Restart,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stats {
    pub uptime_s: u64,
    pub rss_bytes: u64,
    pub cpu_millicores: u32,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub online: Vec<Member>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reply {
    Ok,
    Failed(Failure),
    Status(Stats),
    Logs { cursor: u64, lines: Vec<String> },
    PrivilegeKey(String),
    BackupReady { snapshot_id: u64 },
}

impl Packet for Command {
    const FAMILY: u8 = 4;
    const MAX: usize = 16384;
    fn valid(&self) -> bool {
        match self {
            Self::Configure(s, change) => {
                label(&s.name)
                    && s.welcome.len() <= 8192
                    && s.port != 0
                    && (8..=1024).contains(&s.slots)
                    && !matches!(change, crate::packets::PasswordChange::Set(p) if p.is_empty() || p.len()>256)
            }
            Self::Kick(_, reason) | Self::Ban(Ban { reason, .. }) => reason.len() <= 512,
            _ => true,
        }
    }
}

impl Packet for Reply {
    const FAMILY: u8 = 5;
    // Include per-line length prefixes, cursor, count and discriminant.
    const MAX: usize = 512 * (4096 + 2) + 32;
    fn valid(&self) -> bool {
        match self {
            Self::Status(s) => s.online.len() <= 1024 && s.online.iter().all(Member::valid),
            Self::Logs { lines, .. } => lines.len() <= 512 && lines.iter().all(|l| l.len() <= 4096),
            Self::PrivilegeKey(k) => !k.is_empty() && k.len() <= 256,
            _ => true,
        }
    }
}

pub struct AdminKey(XChaCha20Poly1305);
pub struct Challenge([u8; 32]);
pub struct Pending([u8; 24]);
pub struct Responder([u8; 24]);

fn random<const N: usize>() -> Result<[u8; N], Error> {
    let mut bytes = [0; N];
    OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| Error::Entropy)?;
    Ok(bytes)
}

impl Challenge {
    pub fn fresh() -> Result<Self, Error> {
        Ok(Self(random()?))
    }
    pub fn bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Consumed even on failure: a challenge cannot authorize a second command.
    pub fn accept(self, key: &AdminKey, bytes: &[u8]) -> Result<(Command, Responder), Error> {
        let (cmd, nonce) = key.open(&self.0, bytes)?;
        Ok((cmd, Responder(nonce)))
    }
}

impl AdminKey {
    /// Store the independent per-profile key in an owner-only file.
    pub fn generate_secret() -> Result<Zeroizing<[u8; 32]>, Error> {
        let mut secret = Zeroizing::new([0; 32]);
        OsRng
            .try_fill_bytes(&mut secret[..])
            .map_err(|_| Error::Entropy)?;
        Ok(secret)
    }

    pub fn new(secret: &[u8; 32]) -> Self {
        Self(XChaCha20Poly1305::new(secret.into()))
    }

    pub fn request(
        &self,
        challenge: &[u8; 32],
        command: &Command,
    ) -> Result<(Vec<u8>, Pending), Error> {
        let (frame, nonce) = self.seal(challenge, command)?;
        Ok((frame, Pending(nonce)))
    }

    fn seal<T: Packet>(&self, aad: &[u8], packet: &T) -> Result<(Vec<u8>, [u8; 24]), Error> {
        let nonce = random()?;
        let plain = Zeroizing::new(codec::encode(packet)?);
        let encrypted = self
            .0
            .encrypt(XNonce::from_slice(&nonce), Payload { msg: &plain, aad })
            .map_err(|_| Error::Authentication)?;
        let size = 4 + nonce.len() + encrypted.len();
        let mut frame = Vec::with_capacity(size);
        frame.extend((size as u32).to_be_bytes());
        frame.extend(nonce);
        frame.extend(encrypted);
        Ok((frame, nonce))
    }

    fn open<T: Packet>(&self, aad: &[u8], frame: &[u8]) -> Result<(T, [u8; 24]), Error> {
        if !(OVERHEAD + 1..=OVERHEAD + T::MAX).contains(&frame.len()) {
            return Err(Error::Size);
        }
        if envelope_size::<T>(&frame[..4])? != frame.len() {
            return Err(Error::Size);
        }
        let (head, msg) = frame[4..].split_at(24);
        let nonce = XNonce::from_slice(head);
        let plain = Zeroizing::new(
            self.0
                .decrypt(nonce, Payload { msg, aad })
                .map_err(|_| Error::Authentication)?,
        );
        Ok((codec::decode(&plain)?, (*nonce).into()))
    }
}

const OVERHEAD: usize = 4 + 24 + 16 + codec::PREFIX;
pub const MAX_REQUEST: usize = OVERHEAD + Command::MAX;
pub const MAX_REPLY: usize = OVERHEAD + Reply::MAX;

/// Total bytes including the prefix. Use `Command` on the server and `Reply` on the manager.
pub fn envelope_size<T: Packet>(prefix: &[u8]) -> Result<usize, Error> {
    let bytes = prefix.first_chunk::<4>().ok_or(Error::Incomplete)?;
    let size = u32::from_be_bytes(*bytes) as usize;
    if !(OVERHEAD + 1..=OVERHEAD + T::MAX).contains(&size) {
        return Err(Error::Size);
    }
    Ok(size)
}

impl Responder {
    pub fn respond(self, key: &AdminKey, reply: &Reply) -> Result<Vec<u8>, Error> {
        Ok(key.seal(&self.0, reply)?.0)
    }
}

impl Pending {
    pub fn finish(self, key: &AdminKey, bytes: &[u8]) -> Result<Reply, Error> {
        Ok(key.open(&self.0, bytes)?.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maximum_log_page_fits() -> Result<(), Error> {
        let page = Reply::Logs {
            cursor: u64::MAX,
            lines: vec!["x".repeat(4096); 512],
        };
        assert!(codec::encode(&page)?.len() <= Reply::MAX + codec::PREFIX);
        Ok(())
    }

    #[test]
    fn ipc_binds_request_and_response() -> Result<(), Error> {
        let secret = AdminKey::generate_secret()?;
        let key = AdminKey::new(&secret);
        let challenge = Challenge::fresh()?;
        let (request, pending) = key.request(challenge.bytes(), &Command::IssueKey(5))?;
        assert_eq!(envelope_size::<Command>(&request[..4])?, request.len());
        assert!(envelope_size::<Command>(&u32::MAX.to_be_bytes()).is_err());
        let (_, other) = key.request(challenge.bytes(), &Command::IssueKey(5))?;
        assert!(Challenge::fresh()?.accept(&key, &request).is_err());
        let (cmd, responder) = challenge.accept(&key, &request)?;
        assert!(cmd == Command::IssueKey(5));
        let reply = Reply::PrivilegeKey("secret-value".into());
        let response = responder.respond(&key, &reply)?;
        assert!(other.finish(&key, &response).is_err());
        assert!(pending.finish(&key, &response)? == reply);
        Ok(())
    }

    #[test]
    fn ipc_rejects_tampering_and_wrong_profile() -> Result<(), Error> {
        let secret = AdminKey::generate_secret()?;
        let key = AdminKey::new(&secret);
        let challenge = Challenge::fresh()?;
        let (mut bytes, _) = key.request(challenge.bytes(), &Command::Shutdown)?;
        bytes[24] ^= 1;
        assert!(challenge.accept(&key, &bytes).is_err());
        let challenge = Challenge::fresh()?;
        let (bytes, _) = key.request(challenge.bytes(), &Command::Shutdown)?;
        assert!(challenge.accept(&AdminKey::new(&[1; 32]), &bytes).is_err());
        Ok(())
    }
}
