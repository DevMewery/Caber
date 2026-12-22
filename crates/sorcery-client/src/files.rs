use crate::wire;
use anyhow::{Context, Result, bail, ensure};
use sorcery_proto::packets::{FileInfo, Transfer as T};
use std::{path::Path, time::Duration};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    time::timeout,
};

const IDLE: Duration = Duration::from_secs(30);
const CHUNK: usize = 65536;
#[derive(Clone)]
pub struct Transfers(pub(crate) quinn::Connection);

impl Transfers {
    async fn open(&self, request: T) -> Result<(quinn::SendStream, quinn::RecvStream, FileInfo)> {
        let (mut send, mut recv) = timeout(IDLE, self.0.open_bi()).await??;
        send.set_priority(-10)?;
        timeout(IDLE, wire::write(&mut send, &request)).await??;
        match timeout(IDLE, wire::read(&mut recv)).await?? {
            T::Ready(info) => Ok((send, recv, info)),
            other => bail!("Передача отклонена: {other:?}"),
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
            .context("Неверное имя")?
            .to_owned();
        ensure!(tokio::fs::metadata(path).await?.is_file(), "Не файл");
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
            "Сервер изменил метаданные"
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
        ensure!(reply == T::Complete, "Ошибка загрузки: {reply:?}");
        Ok(info)
    }
    pub async fn download(
        &self,
        channel: u32,
        expected: &FileInfo,
        dest: &Path,
        progress: impl Fn(u64, u64),
    ) -> Result<()> {
        ensure!(!dest.try_exists()?, "Файл уже существует");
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
        ensure!(&info == expected, "Файл изменился, обновите список");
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
            "Избыточные данные"
        );
        ensure!(
            *hash.finalize().as_bytes() == info.blake3,
            "BLAKE3 не совпадает"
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
