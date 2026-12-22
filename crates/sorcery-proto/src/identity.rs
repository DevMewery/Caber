use std::{
    fmt,
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    path::Path,
};

use ed25519_dalek::{Signature, SignatureError, Signer, SigningKey, VerifyingKey};
use rand_core::OsRng;
use serde::{Deserialize, Serialize};
use serde_big_array::BigArray;
use zeroize::Zeroizing;

const MAGIC: &[u8; 8] = b"SORCERY\x01";
const LOGIN_DOMAIN: &[u8] = b"SorceryVoice/QUIC/login/v1\0";
/// Use with an empty context and 32 bytes of output on the established connection.
pub const TLS_EXPORTER_LABEL: &[u8] = b"EXPORTER-SorceryVoice-login-v1";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd, Serialize, Deserialize)]
pub struct Uid(pub [u8; 32]);

impl Uid {
    pub fn from_public_key(key: &[u8; 32]) -> Self {
        Self(*blake3::hash(key).as_bytes())
    }
}

impl fmt::Display for Uid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&blake3::Hash::from(self.0), f)
    }
}

/// Dalek's default `zeroize` feature clears the secret seed on drop.
pub struct Identity(SigningKey);

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct LoginProof {
    pub public_key: [u8; 32],
    #[serde(with = "BigArray")]
    pub signature: [u8; 64],
}

fn login_message(
    challenge: &[u8; 32],
    exporter: &[u8; 32],
) -> Zeroizing<[u8; LOGIN_DOMAIN.len() + 64]> {
    let mut message = Zeroizing::new([0; LOGIN_DOMAIN.len() + 64]);
    let (domain, body) = message.split_at_mut(LOGIN_DOMAIN.len());
    domain.copy_from_slice(LOGIN_DOMAIN);
    body[..32].copy_from_slice(challenge);
    body[32..].copy_from_slice(exporter);
    message
}

impl Identity {
    pub fn generate() -> Self {
        Self(SigningKey::generate(&mut OsRng))
    }

    pub fn public_key(&self) -> [u8; 32] {
        self.0.verifying_key().to_bytes()
    }

    pub fn uid(&self) -> Uid {
        Uid::from_public_key(&self.public_key())
    }

    pub fn sign_challenge(&self, challenge: &[u8; 32], exporter: &[u8; 32]) -> LoginProof {
        let message = login_message(challenge, exporter);
        LoginProof {
            public_key: self.public_key(),
            signature: self.0.sign(&message[..]).to_bytes(),
        }
    }

    /// Create a new unencrypted `.sorceryid`: versioned header, seed, public key.
    pub fn export(&self, path: impl AsRef<Path>) -> io::Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let path = path.as_ref();
        let mut file = options.open(path)?;
        let result = (|| {
            file.write_all(MAGIC)?;
            file.write_all(self.0.as_bytes())?;
            file.write_all(&self.public_key())?;
            file.sync_all()
        })();
        if result.is_err() {
            drop(file);
            let _ = std::fs::remove_file(path);
        }
        result
    }

    /// Recompute the public key to detect corruption. This cannot detect
    /// replacement of the entire file with a different valid identity.
    pub fn import(path: impl AsRef<Path>) -> io::Result<Self> {
        let mut file = File::open(path)?;
        let metadata = file.metadata()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o077 != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "identity must be accessible only to its owner",
                ));
            }
        }
        let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid .sorceryid");
        if !metadata.is_file() || metadata.len() != (MAGIC.len() + 64) as u64 {
            return Err(invalid());
        }
        let mut header = [0; MAGIC.len()];
        file.read_exact(&mut header)?;
        if &header != MAGIC {
            return Err(invalid());
        }
        let mut seed = Zeroizing::new([0; 32]);
        let mut public_key = [0; 32];
        file.read_exact(&mut seed[..])?;
        file.read_exact(&mut public_key)?;
        let identity = Self(SigningKey::from_bytes(&seed));
        if identity.public_key() != public_key || file.read(&mut [0])? != 0 {
            return Err(invalid());
        }
        Ok(identity)
    }
}

impl LoginProof {
    /// Supply the server's one-time challenge and the local TLS exporter.
    pub fn verify(&self, challenge: &[u8; 32], exporter: &[u8; 32]) -> Result<Uid, SignatureError> {
        let key = VerifyingKey::from_bytes(&self.public_key)?;
        let message = login_message(challenge, exporter);
        key.verify_strict(&message[..], &Signature::from_bytes(&self.signature))?;
        Ok(Uid::from_public_key(&self.public_key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn proof_binds_key_challenge_and_connection() {
        let identity = Identity::generate();
        let proof = identity.sign_challenge(&[1; 32], &[2; 32]);
        let wire = postcard::to_allocvec(&proof).unwrap();
        let mut decoded: LoginProof = postcard::from_bytes(&wire).unwrap();
        assert_eq!(decoded, proof);
        assert_eq!(decoded.verify(&[1; 32], &[2; 32]).unwrap(), identity.uid());
        assert!(decoded.verify(&[3; 32], &[2; 32]).is_err());
        assert!(decoded.verify(&[1; 32], &[3; 32]).is_err());
        decoded.public_key = Identity::generate().public_key();
        assert!(decoded.verify(&[1; 32], &[2; 32]).is_err());
        decoded.public_key = proof.public_key;
        decoded.signature[0] ^= 1;
        assert!(decoded.verify(&[1; 32], &[2; 32]).is_err());
    }

    #[test]
    fn strict_verification_rejects_identity_point() {
        let mut proof = LoginProof {
            public_key: [0; 32],
            signature: [0; 64],
        };
        proof.public_key[0] = 1;
        proof.signature[0] = 1;
        assert!(proof.verify(&[1; 32], &[2; 32]).is_err());
    }

    #[test]
    fn private_file_round_trip_and_integrity() -> io::Result<()> {
        let identity = Identity::generate();
        let uid = identity.uid();
        assert_eq!(
            uid.to_string(),
            blake3::hash(&identity.public_key()).to_string()
        );
        let path = std::env::temp_dir().join(format!("{uid}.sorceryid"));
        identity.export(&path)?;
        assert_eq!(
            Identity::generate().export(&path).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(Identity::import(&path)?.uid(), uid);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
            fs::set_permissions(&path, fs::Permissions::from_mode(0o620))?;
            assert!(
                matches!(Identity::import(&path), Err(e) if e.kind() == io::ErrorKind::PermissionDenied)
            );
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        }
        let mut bytes = Zeroizing::new(fs::read(&path)?);
        for offset in [0, MAGIC.len(), MAGIC.len() + 32] {
            bytes[offset] ^= 1;
            fs::write(&path, &bytes[..])?;
            assert!(Identity::import(&path).is_err());
            bytes[offset] ^= 1;
        }
        fs::write(&path, &bytes[..bytes.len() - 1])?;
        assert!(Identity::import(&path).is_err());
        fs::write(&path, &bytes[..])?;
        OpenOptions::new()
            .append(true)
            .open(&path)?
            .write_all(&[0])?;
        assert!(Identity::import(&path).is_err());
        fs::remove_file(path)
    }
}
