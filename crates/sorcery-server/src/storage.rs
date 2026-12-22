use crate::{ADMIN, Catalog, GUEST, LOBBY};
use anyhow::{Context, Result, anyhow, ensure};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use rand_core::{OsRng, RngCore};
use rusqlite::{Connection, MAIN_DB, OpenFlags};
use serde::{Deserialize, Serialize};
use sorcery_proto::{
    DEFAULT_PORT,
    admin::{AdminKey, Settings},
    packets::{Channel, Group, Lifetime, Profile, Scope},
    permissions::{Permission::*, Permissions},
};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    net::{IpAddr, Ipv4Addr},
    path::{Path, PathBuf},
};

#[derive(Clone, Serialize, Deserialize)]
pub struct Config {
    pub settings: Settings,
    pub password_hash: Option<String>,
    pub admin_port: u16,
    pub bind: IpAddr,
    pub quota_bytes: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            settings: Settings {
                name: "SorceryVoice".into(),
                welcome: String::new(),
                port: DEFAULT_PORT,
                slots: 32,
                upnp: false,
            },
            password_hash: None,
            admin_port: 0,
            bind: Ipv4Addr::UNSPECIFIED.into(),
            quota_bytes: 1024 * 1024 * 1024,
        }
    }
}

impl Config {
    fn validate(&self) -> Result<()> {
        let s = &self.settings;
        ensure!(
            !s.name.trim().is_empty()
                && s.name.len() <= 128
                && !s.name.chars().any(char::is_control),
            "invalid server name"
        );
        ensure!(
            s.welcome.len() <= 8192,
            "welcome message exceeds 8192 bytes"
        );
        ensure!((8..=1024).contains(&s.slots), "slots must be in 8..=1024");
        ensure!(self.quota_bytes <= i64::MAX as u64, "quota out of range");
        if let Some(hash) = &self.password_hash {
            let parsed = PasswordHash::new(hash)?;
            ensure!(
                parsed.algorithm.as_str() == "argon2id"
                    && parsed.salt.is_some()
                    && parsed.hash.is_some(),
                "invalid server password hash"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    Clan,
    Friends,
    Esports,
    Empty,
}

pub fn hash_password(s: &str) -> Result<String> {
    ensure!((1..=256).contains(&s.len()), "invalid password length");
    let mut salt = [0; 16];
    OsRng
        .try_fill_bytes(&mut salt)
        .map_err(|e| anyhow!("{e}"))?;
    Ok(Argon2::default()
        .hash_password(s.as_bytes(), &SaltString::encode_b64(&salt)?)?
        .to_string())
}

pub fn verify_password(hash: &str, s: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|parsed| {
        parsed.algorithm.as_str() == "argon2id"
            && Argon2::default()
                .verify_password(s.as_bytes(), &parsed)
                .is_ok()
    })
}

pub fn issue_key(c: &mut Catalog, group: u32) -> Result<String> {
    ensure!(c.groups.contains_key(&group), "unknown group {group}");
    let mut secret = [0; 32];
    OsRng
        .try_fill_bytes(&mut secret)
        .map_err(|e| anyhow!("{e}"))?;
    let token = blake3::Hash::from_bytes(secret).to_hex().to_string();
    c.keys
        .insert(*blake3::hash(token.as_bytes()).as_bytes(), group);
    Ok(token)
}

fn initial_catalog(preset: Preset) -> Catalog {
    let mut c = Catalog::default();
    let mut guest = Permissions::default();
    let mut admin = Permissions::default();
    let basic = [Join, Subscribe, Talk, Poke, FileDownload, FileUpload];
    for action in basic {
        guest.grant(action, 10);
    }
    for action in basic.into_iter().chain([
        Move,
        KickChannel,
        KickServer,
        Ban,
        ChannelModify,
        PermissionsModify,
        GrantTalkPower,
    ]) {
        admin.grant(action, u16::MAX);
        admin.set_needed_power(action, u16::MAX);
    }
    for (id, name, permissions) in [(GUEST, "Guest", guest), (ADMIN, "Admin", admin)] {
        c.groups.insert(
            id,
            Group {
                id,
                name: name.into(),
                scope: Scope::Server,
                permissions,
                icon: None,
            },
        );
    }

    let rooms: &[&str] = match preset {
        Preset::Clan => &["[cspacer] Clan", "Raid", "Squad 1", "Squad 2", "AFK"],
        Preset::Friends => &["[cspacer] Friends", "Lounge", "Music", "AFK"],
        Preset::Esports => &["[cspacer] Match", "Team A", "Team B", "Spectators", "AFK"],
        Preset::Empty => &[],
    };
    for (id, name) in (LOBBY..).zip(std::iter::once("Lobby").chain(rooms.iter().copied())) {
        let mut thresholds = Permissions::default();
        if name.starts_with("[cspacer]") {
            thresholds.set_needed_power(Join, u16::MAX);
        }
        let music = name == "Music";
        c.channels.insert(
            id,
            Channel {
                id,
                parent: name.starts_with("Squad ").then_some(3),
                order: id as i32,
                name: name.into(),
                topic: String::new(),
                lifetime: Lifetime::Permanent,
                locked: false,
                slots: None,
                profile: if music {
                    Profile::Music
                } else {
                    Profile::Voice
                },
                bitrate_kbps: if music { 128 } else { 64 },
                thresholds,
            },
        );
    }
    c
}

fn directory(path: &Path, recursive: bool) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    builder.mode(0o700);
    builder.recursive(recursive).create(path)?;
    ensure!(
        path.symlink_metadata()?.is_dir(),
        "expected a profile directory"
    );
    Ok(())
}

fn private_file(path: &Path, new: bool) -> Result<File> {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    options.mode(0o600);
    Ok(options
        .write(true)
        .create(true)
        .create_new(new)
        .truncate(false)
        .open(path)?)
}

pub fn load_config(root: &Path) -> Result<Config> {
    let text = fs::read_to_string(root.join("config.toml"))?;
    let config: Config = toml::from_str(&text)?;
    config.validate()?;
    Ok(config)
}

pub fn save_config(root: &Path, config: &Config) -> Result<()> {
    config.validate()?;
    let mut tmp = tempfile::NamedTempFile::new_in(root)?;
    tmp.write_all(toml::to_string_pretty(config)?.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist(root.join("config.toml"))?;
    #[cfg(unix)]
    File::open(root)?.sync_all()?;
    Ok(())
}

pub fn init(
    root: &Path,
    mut config: Config,
    preset: Preset,
    password: Option<&str>,
) -> Result<String> {
    config.validate()?;
    directory(root, true)?;
    ensure!(
        fs::read_dir(root)?.next().is_none(),
        "profile directory is not empty"
    );
    #[cfg(unix)]
    fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
    if let Some(password) = password {
        config.password_hash = Some(hash_password(password)?);
    }
    let mut catalog = initial_catalog(preset);
    let token = issue_key(&mut catalog, ADMIN)?;
    let tls = rcgen::generate_simple_self_signed(vec!["localhost".into()])?;
    let secret = AdminKey::generate_secret()?;
    let config = toml::to_string_pretty(&config)?;

    // Reserve the profile before publishing anything. Never replace an existing file.
    let lock = private_file(&root.join("profile.lock"), true)?;
    fs2::FileExt::try_lock_exclusive(&lock)?;
    directory(&root.join("files"), false)?;
    private_file(&root.join("server.db"), true)?;
    let mut store = Store::connect(root, lock)?;
    store.db.execute_batch(
        "CREATE TABLE catalog (id INTEGER PRIMARY KEY CHECK(id=1), data BLOB NOT NULL)",
    )?;
    store.save(&catalog)?;
    for (name, bytes) in [
        ("cert.der", tls.cert.der().as_ref()),
        ("key.der", tls.key_pair.serialize_der().as_slice()),
        ("admin.key", &secret[..]),
        ("config.toml", config.as_bytes()),
    ] {
        let mut file = private_file(&root.join(name), true)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    Ok(token)
}

pub struct Store {
    root: PathBuf,
    db: Connection,
    _lock: File,
}

impl Store {
    fn connect(root: &Path, lock: File) -> Result<Self> {
        let db = Connection::open_with_flags(
            root.join("server.db"),
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        Ok(Self {
            root: root.into(),
            db,
            _lock: lock,
        })
    }

    /// Exclusive offline access without applying server-start channel expiry.
    pub fn maintenance(root: &Path) -> Result<(Self, Catalog)> {
        ensure!(
            root.join("files").symlink_metadata()?.is_dir(),
            "invalid files directory"
        );
        let lock = private_file(&root.join("profile.lock"), false)?;
        fs2::FileExt::try_lock_exclusive(&lock).context("profile already in use")?;
        let store = Self::connect(root, lock)?;
        let bytes: Vec<u8> =
            store
                .db
                .query_row("SELECT data FROM catalog WHERE id=1", [], |row| row.get(0))?;
        let (c, rest) = postcard::take_from_bytes::<Catalog>(&bytes)
            .map_err(|e| anyhow!("invalid catalog: {e}"))?;
        ensure!(rest.is_empty(), "trailing catalog data");
        Ok((store, c))
    }

    pub fn open(root: &Path) -> Result<(Self, Catalog)> {
        let (mut store, mut c) = Self::maintenance(root)?;
        if c.channels
            .values()
            .any(|ch| ch.lifetime != Lifetime::Permanent)
        {
            c.channels
                .retain(|_, ch| ch.lifetime == Lifetime::Permanent);
            let retained: std::collections::BTreeSet<_> = c.channels.keys().copied().collect();
            for ch in c.channels.values_mut() {
                ch.parent = ch.parent.filter(|id| retained.contains(id));
            }
            c.passwords.retain(|id, _| retained.contains(id));
            c.groups.retain(|_, group| match group.scope {
                Scope::Server => true,
                Scope::Channel(id) => retained.contains(&id),
            });
            c.keys.retain(|_, id| c.groups.contains_key(id));
            c.memberships.retain(|_, groups| {
                groups.retain(|id| c.groups.contains_key(id));
                !groups.is_empty()
            });
            c.files.retain(|_, (channel, _)| retained.contains(channel));
            store.save(&c)?;
        }
        // Sweep after commit, including orphaned uploads left by an interrupted cleanup.
        for entry in fs::read_dir(root.join("files"))? {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.ends_with(".part")
                    || name
                        .parse::<u64>()
                        .is_ok_and(|id| !c.files.contains_key(&id))
                {
                    fs::remove_file(entry.path())?;
                }
            }
        }
        Ok((store, c))
    }

    pub fn save(&mut self, c: &Catalog) -> Result<()> {
        let data = postcard::to_allocvec(c).map_err(|e| anyhow!("cannot encode catalog: {e}"))?;
        let tx = self.db.transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO catalog (id,data) VALUES (1,?1)",
            [data],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn snapshot(&self, dest: &Path) -> Result<()> {
        if let Some(parent) = dest.parent() {
            if !parent.as_os_str().is_empty() {
                directory(parent, true)?;
            }
        }
        directory(dest, false)?;
        let result = self.copy_profile(dest);
        if result.is_err() {
            let _ = fs::remove_dir_all(dest);
        }
        result
    }

    fn copy_profile(&self, dest: &Path) -> Result<()> {
        let db = dest.join("server.db");
        private_file(&db, true)?;
        self.db.backup(MAIN_DB, db, None)?;
        for name in ["config.toml", "cert.der", "key.der", "admin.key"] {
            copy_private(&self.root.join(name), &dest.join(name))?;
        }
        let files = dest.join("files");
        directory(&files, false)?;
        for entry in fs::read_dir(self.root.join("files"))? {
            let entry = entry?;
            let name = entry.file_name();
            if name
                .to_str()
                .is_some_and(|s| s.parse::<u64>().is_ok_and(|id| id.to_string() == s))
                && entry.file_type()?.is_file()
            {
                copy_private(&entry.path(), &files.join(name))?;
            }
        }
        Ok(())
    }
}

fn copy_private(src: &Path, dest: &Path) -> Result<()> {
    ensure!(src.symlink_metadata()?.is_file(), "expected a regular file");
    let mut output = private_file(dest, true)?;
    std::io::copy(&mut File::open(src)?, &mut output)?;
    output.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sorcery_proto::{identity::Uid, packets::FileInfo};

    #[test]
    fn profile_secrets_lock_and_config() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let token = init(root, Config::default(), Preset::Friends, Some("passphrase"))?;
        let mut config = load_config(root)?;
        let hash = config.password_hash.as_deref().unwrap();
        assert!(hash.starts_with("$argon2id$"));
        assert!(verify_password(hash, "passphrase"));
        assert!(!verify_password(hash, "wrong"));
        assert!(!verify_password("invalid", "passphrase"));
        assert_eq!(fs::read(root.join("admin.key"))?.len(), 32);
        assert!(init(root, Config::default(), Preset::Empty, None).is_err());
        config.settings.name = "Changed".into();
        save_config(root, &config)?;
        assert!(load_config(root)?.settings == config.settings);
        #[cfg(unix)]
        for name in ["admin.key", "key.der", "server.db", "config.toml"] {
            assert_eq!(root.join(name).metadata()?.permissions().mode() & 0o077, 0);
        }
        let (store, mut c) = Store::open(root)?;
        assert!(Store::open(root).is_err());
        assert_eq!(token.len(), 64);
        assert_eq!(
            c.keys.get(blake3::hash(token.as_bytes()).as_bytes()),
            Some(&ADMIN)
        );
        assert!(issue_key(&mut c, 999).is_err());
        assert_eq!(c.groups[&GUEST].permissions.power(FileUpload), Some(10));
        assert_eq!(c.groups[&GUEST].permissions.power(Ban), None);
        assert_eq!(c.groups[&ADMIN].permissions.power(Ban), Some(u16::MAX));
        drop(store);
        Store::open(root)?;
        Ok(())
    }

    #[test]
    fn presets_have_valid_permanent_lobby() {
        for preset in [
            Preset::Clan,
            Preset::Friends,
            Preset::Esports,
            Preset::Empty,
        ] {
            let c = initial_catalog(preset);
            assert_eq!(c.channels[&LOBBY].lifetime, Lifetime::Permanent);
            assert!(c.channels.values().all(Channel::valid));
            assert_eq!(c.channels.len() == 1, preset == Preset::Empty);
        }
    }

    #[test]
    fn snapshot_and_restart_cleanup() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        init(root, Config::default(), Preset::Clan, None)?;
        let (mut store, mut c) = Store::open(root)?;
        c.channels.get_mut(&2).unwrap().lifetime = Lifetime::Temporary;
        c.channels.get_mut(&3).unwrap().lifetime = Lifetime::SemiPermanent;
        c.channels.get_mut(&4).unwrap().parent = Some(3);
        c.passwords.insert(3, "hash".into());
        let uid = Uid([1; 32]);
        c.groups.insert(
            3,
            Group {
                id: 3,
                scope: Scope::Channel(2),
                ..c.groups[&GUEST].clone()
            },
        );
        c.memberships.insert(uid, vec![GUEST, 3]);
        issue_key(&mut c, 3)?;
        for id in 1..=3 {
            let info = FileInfo {
                id,
                name: "data".into(),
                size: 1,
                blake3: *blake3::hash(b"x").as_bytes(),
            };
            c.files.insert(id, (id as u32, info));
            fs::write(root.join(format!("files/{id}")), b"x")?;
        }
        fs::write(root.join("files/4.part"), b"x")?;
        store.save(&c)?;
        let dest = root.join("snapshots/1");
        store.snapshot(&dest)?;
        assert!(store.snapshot(&dest).is_err());
        assert!(!dest.join("profile.lock").exists());
        assert!(!dest.join("snapshots").exists());
        assert!(!dest.join("files/4.part").exists());
        assert_eq!(fs::read(dest.join("files/3"))?, b"x");
        let (copy, restored) = Store::open(&dest)?;
        assert_eq!(restored.memberships[&uid], [GUEST]);
        assert!(!restored.groups.contains_key(&3));
        assert!(!restored.keys.values().any(|&id| id == 3));
        assert!(restored.passwords.is_empty());
        assert_eq!(restored.channels[&4].parent, None);
        assert_eq!(restored.files.len(), 1);
        assert!(dest.join("files/1").exists());
        assert!(!dest.join("files/2").exists());
        assert!(!dest.join("files/3").exists());
        assert!(root.join("files/3").exists());
        drop(copy);
        assert_eq!(Store::open(&dest)?.1.channels, restored.channels);
        Ok(())
    }
}
