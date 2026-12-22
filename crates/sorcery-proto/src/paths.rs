use directories::BaseDirs;
use std::{fs, io, path::PathBuf};

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct Paths {
    pub config: PathBuf,
    pub data: PathBuf,
}

impl Paths {
    pub fn discover() -> io::Result<Self> {
        let dirs = BaseDirs::new()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no user directories"))?;
        let name = if cfg!(windows) {
            "SorceryVoice"
        } else {
            "sorceryvoice"
        };
        Ok(Self {
            config: dirs.config_dir().join(name),
            data: dirs.data_dir().join(name),
        })
    }

    pub fn create(&self) -> io::Result<()> {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&self.config)?;
        builder.create(&self.data)
    }
}
