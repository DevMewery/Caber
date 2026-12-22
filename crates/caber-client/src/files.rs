use crate::wire;
use anyhow::{Context, Result, bail, ensure};
use caber_proto::packets::{FileInfo, Transfer as T};
use std::{path::Path, time::Duration};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    time::timeout,
};

const IDLE: Duration = Duration::from_secs(30);
const CHUNK: usize = 65536;
#[derive(Clone)]
pub struct Transfers(pub(crate) Option<quinn::Connection>);

impl Transfers {
    async fn open(&self, request: T) -> Result<(quinn::SendStream, quinn::RecvStream, FileInfo)> {
        let conn = self
            .0
            .as_ref()
            .context("File transfers are only supported on Caber servers")?;
        let (mut send, mut recv) = timeout(IDLE, conn.open_bi()).await??;
        send.set_priority(-10)?;
        timeout(IDLE, wire::write(&mut send, &request)).await??;
        match timeout(IDLE, wire::read(&mut recv)).await?? {
            T::Ready(info) => Ok((send, recv, info)),
            other => bail!("Transfer rejected: {other:?}"),
        }
    }
    pub async fn upload(
        &self,
        channel: u32,
        path: &Path,
        progress: impl Fn(u64, u64),
    ) -> Result<FileInfo> {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .context("Invalid file name")?
            .to_owned();
        ensure!(tokio::fs::metadata(path).await?.is_file(), "Not a file");
        let mut file = File::open(path).await?;
        let size = file.metadata().await?.len();
        let mut buf = vec![0; CHUNK];
        let mut hash = blake3::Hasher::new();
        let mut left = size;
        while left != 0 {
            let n = left.min(CHUNK as u64) as usize;
            file.read_exact(&mut buf[..n]).await?;
            hash.update(&buf[..n]);
            left -= n as u64;
        }
        file.rewind().await?;
        let blake3 = *hash.finalize().as_bytes();
        let (mut send, mut recv, info) = self
            .open(T::Upload {
                channel,
                name: name.clone(),
                size,
                blake3,
            })
            .await?;
        ensure!(
            info.name == name && info.size == size && info.blake3 == blake3,
            "Server modified metadata"
        );
        left = size;
        while left != 0 {
            let n = left.min(CHUNK as u64) as usize;
            file.read_exact(&mut buf[..n]).await?;
            timeout(IDLE, send.write_all(&buf[..n])).await??;
            left -= n as u64;
            progress(size - left, size);
        }
        send.finish()?;
        let reply = timeout(IDLE, wire::read::<T>(&mut recv)).await??;
        ensure!(reply == T::Complete, "Upload failed: {reply:?}");
        Ok(info)
    }
    pub async fn download(
        &self,
        channel: u32,
        expected: &FileInfo,
        dest: &Path,
        progress: impl Fn(u64, u64),
    ) -> Result<()> {
        ensure!(!dest.try_exists()?, "File already exists");
        let dir = dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let (file, temp) = tempfile::NamedTempFile::new_in(dir)?.into_parts();
        let mut file = File::from_std(file);
        let (mut send, mut recv, info) = self
            .open(T::Download {
                channel,
                file: expected.id,
            })
            .await?;
        ensure!(&info == expected, "File changed, refresh the list");
        let mut hash = blake3::Hasher::new();
        let mut buf = vec![0; CHUNK];
        let mut left = info.size;
        while left > 0 {
            let n = left.min(CHUNK as u64) as usize;
            timeout(IDLE, recv.read_exact(&mut buf[..n])).await??;
            file.write_all(&buf[..n]).await?;
            hash.update(&buf[..n]);
            left -= n as u64;
            progress(info.size - left, info.size);
        }
        ensure!(
            timeout(IDLE, recv.read(&mut buf[..1])).await??.is_none(),
            "Unexpected trailing data"
        );
        ensure!(
            *hash.finalize().as_bytes() == info.blake3,
            "BLAKE3 checksum mismatch"
        );
        file.flush().await?;
        file.sync_all().await?;
        drop(file);
        temp.persist_noclobber(dest)?;
        timeout(IDLE, wire::write(&mut send, &T::Complete)).await??;
        send.finish()?;
        Ok(())
    }
}
