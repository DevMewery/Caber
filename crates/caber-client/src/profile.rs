use anyhow::{Context, Result, ensure};
use caber_proto::{identity::Identity, paths::Paths};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::Path,
};

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    #[default]
    Caber,
    TeamSpeak,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Bookmark {
    pub address: String,
    pub nick: String,
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default)]
    pub protocol: Protocol,
}

#[derive(Serialize, Deserialize, Default)]
pub struct Preferences {
    #[serde(default)]
    pub servers: BTreeMap<String, Bookmark>,
    #[serde(default)]
    pub volume: BTreeMap<String, u16>,
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub disabled_mods: BTreeSet<String>,
}

impl Preferences {
    pub fn load(dir: &Path) -> Result<Self> {
        match fs::read_to_string(dir.join("client.toml")) {
            Ok(data) => Ok(toml::from_str(&data).context("client.toml")?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }
    pub fn save(&self, dir: &Path) -> Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(toml::to_string_pretty(self)?.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(dir.join("client.toml"))?;
        Ok(())
    }
}

pub fn identity(paths: &Paths, custom: Option<&Path>) -> Result<Identity> {
    if let Some(path) = custom {
        return Ok(Identity::import(path)?);
    }
    let dest = paths.config.join("default.caberid");
    if !dest.try_exists()? {
        let stage = tempfile::tempdir_in(&paths.config)?;
        let file = stage.path().join("new.caberid");
        Identity::generate().export(&file)?;
        if let Err(e) = fs::hard_link(file, &dest) {
            if e.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(e.into());
            }
        }
    }
    Ok(Identity::import(dest)?)
}

pub fn fingerprint(path: &Path) -> Result<String> {
    let meta = fs::metadata(path)?;
    ensure!(
        meta.is_file() && meta.len() <= 65536,
        "Expected a cert.der file"
    );
    Ok(blake3::hash(&fs::read(path)?).to_hex().to_string())
}
