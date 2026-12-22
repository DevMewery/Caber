use crate::{Shared, State, wire};
use quinn::{RecvStream, SendStream};
use rand_core::{OsRng, RngCore};
use sorcery_proto::{
    packets::{Failure, FileInfo, ServerPacket, Transfer},
    permissions::Permission,
};
use std::{fs, path::PathBuf, time::Duration};
use tempfile::TempPath;
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncWriteExt},
    time::timeout,
};

const CHUNK: usize = 64 * 1024;
const IDLE: Duration = Duration::from_secs(30);
const MAX_TRANSFER: Duration = Duration::from_secs(60 * 60);

fn authorize(state: &State, session: u32, channel: u32, action: Permission) -> Result<(), Failure> {
    if !state.file_access(session, channel, action) {
        return Err(Failure::Denied);
    }
    Ok(())
}

fn lookup(state: &State, channel: u32, id: u64) -> Result<&FileInfo, Failure> {
    match state.catalog.files.get(&id) {
        Some((owner, info)) if *owner == channel => Ok(info),
        _ => Err(Failure::NotFound),
    }
}

pub(crate) fn list(
    state: &State,
    session: u32,
    channel: u32,
) -> Result<Vec<ServerPacket>, Failure> {
    authorize(state, session, channel, Permission::FileDownload)?;
    Ok(state
        .catalog
        .files
        .values()
        .filter(|(owner, _)| *owner == channel)
        .map(|(_, info)| ServerPacket::FileEntry(channel, info.clone()))
        .chain(std::iter::once(ServerPacket::FilesEnd(channel)))
        .collect())
}

pub(crate) fn delete(
    state: &mut State,
    session: u32,
    channel: u32,
    id: u64,
) -> Result<(), Failure> {
    authorize(state, session, channel, Permission::ChannelModify)?;
    lookup(state, channel, id)?;
    let path = state.root.join("files").join(id.to_string());
    let mut next = state.catalog.clone();
    next.files.remove(&id);
    // A failed catalog write must leave the original file available.
    state.commit(next)?;
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(Failure::Internal),
    }
}

fn check_quota(state: &State, extra: u64) -> Result<(), Failure> {
    let reserved = state.reserved.checked_add(extra).ok_or(Failure::Full)?;
    let total = state
        .catalog
        .files
        .values()
        .try_fold(reserved, |used, (_, info)| used.checked_add(info.size));
    if total.is_some_and(|used| used <= state.config.quota_bytes) {
        Ok(())
    } else {
        Err(Failure::Full)
    }
}

struct Reservation {
    shared: Shared,
    bytes: u64,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        // Cancellation can happen while waiting for the commit lock.
        let bytes = self.bytes;
        if bytes == 0 {
            return;
        }
        if let Ok(mut state) = self.shared.state.try_lock() {
            state.reserved -= bytes;
        } else {
            let shared = self.shared.clone();
            tokio::spawn(async move {
                shared.state.lock().await.reserved -= bytes;
            });
        }
    }
}

fn publish(
    state: &mut State,
    session: u32,
    channel: u32,
    info: FileInfo,
    temp: TempPath,
) -> Result<(), Failure> {
    authorize(state, session, channel, Permission::FileUpload)?;
    check_quota(state, 0)?;
    if state.catalog.files.len() >= 4096
        || state
            .catalog
            .files
            .values()
            .filter(|(room, _)| *room == channel)
            .count()
            >= 1024
    {
        return Err(Failure::Full);
    }
    if state.catalog.files.contains_key(&info.id) {
        return Err(Failure::Conflict);
    }
    let path = state.root.join("files").join(info.id.to_string());
    let mut next = state.catalog.clone();
    next.files.insert(info.id, (channel, info));
    temp.persist_noclobber(&path).map_err(|e| {
        if e.error.kind() == std::io::ErrorKind::AlreadyExists {
            Failure::Conflict
        } else {
            Failure::Internal
        }
    })?;
    if let Err(error) = state.commit(next) {
        let _ = fs::remove_file(path);
        return Err(error);
    }
    Ok(())
}

async fn receive(
    dir: PathBuf,
    info: &FileInfo,
    send: &mut SendStream,
    recv: &mut RecvStream,
) -> Result<TempPath, Failure> {
    let temp = tokio::task::spawn_blocking(move || {
        fs::create_dir_all(&dir)?;
        tempfile::Builder::new().suffix(".part").tempfile_in(dir)
    })
    .await
    .map_err(|_| Failure::Internal)?
    .map_err(|_| Failure::Internal)?;
    let (file, path) = temp.into_parts();
    let mut file = File::from_std(file);
    reply(send, Transfer::Ready(info.clone()))
        .await
        .map_err(|_| Failure::Internal)?;

    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0; CHUNK];
    let mut left = info.size;
    while left > 0 {
        let n = left.min(CHUNK as u64) as usize;
        timeout(IDLE, recv.read_exact(&mut buf[..n]))
            .await
            .map_err(|_| Failure::Invalid)?
            .map_err(|_| Failure::Invalid)?;
        hasher.update(&buf[..n]);
        file.write_all(&buf[..n])
            .await
            .map_err(|_| Failure::Internal)?;
        left -= n as u64;
    }
    if hasher.finalize().as_bytes() != &info.blake3 {
        return Err(Failure::Invalid);
    }
    // v1 is size-delimited: reject queued excess bytes without requiring
    // clients to half-close their stream before waiting for Complete.
    if matches!(
        timeout(Duration::ZERO, recv.read(&mut [0])).await,
        Ok(Ok(Some(_)) | Err(_))
    ) {
        return Err(Failure::Invalid);
    }
    file.flush().await.map_err(|_| Failure::Internal)?;
    file.sync_all().await.map_err(|_| Failure::Internal)?;
    Ok(path)
}

async fn upload(
    shared: Shared,
    session: u32,
    channel: u32,
    mut info: FileInfo,
    send: &mut SendStream,
    recv: &mut RecvStream,
) -> Result<(), Failure> {
    let dir = {
        let mut state = shared.state.lock().await;
        authorize(&state, session, channel, Permission::FileUpload)?;
        check_quota(&state, info.size)?;
        let mut bytes = [0; 8];
        OsRng
            .try_fill_bytes(&mut bytes)
            .map_err(|_| Failure::Internal)?;
        info.id = u64::from_le_bytes(bytes);
        if info.id == 0 || state.catalog.files.contains_key(&info.id) {
            return Err(Failure::Conflict);
        }
        state.reserved += info.size;
        state.root.join("files")
    };
    let mut reservation = Reservation {
        shared,
        bytes: info.size,
    };
    let temp = timeout(MAX_TRANSFER, receive(dir, &info, send, recv))
        .await
        .unwrap_or(Err(Failure::Invalid));
    let mut state = reservation.shared.state.lock().await;
    let result = temp.and_then(|path| publish(&mut state, session, channel, info, path));
    state.reserved -= reservation.bytes;
    reservation.bytes = 0;
    result
}

async fn open_download(
    shared: &Shared,
    session: u32,
    channel: u32,
    id: u64,
) -> Result<(File, FileInfo), Failure> {
    let (path, info) = {
        let state = shared.state.lock().await;
        authorize(&state, session, channel, Permission::FileDownload)?;
        let info = lookup(&state, channel, id)?.clone();
        (state.root.join("files").join(id.to_string()), info)
    };
    let file = File::open(path).await.map_err(|_| Failure::NotFound)?;
    let meta = file.metadata().await.map_err(|_| Failure::Internal)?;
    if !meta.is_file() || meta.len() != info.size {
        return Err(Failure::Internal);
    }
    let state = shared.state.lock().await;
    authorize(&state, session, channel, Permission::FileDownload)?;
    if lookup(&state, channel, id)? != &info {
        return Err(Failure::Conflict);
    }
    Ok((file, info))
}

async fn download(
    mut file: File,
    info: FileInfo,
    send: &mut SendStream,
    recv: &mut RecvStream,
) -> anyhow::Result<()> {
    let mut left = info.size;
    reply(send, Transfer::Ready(info)).await?;
    let mut buf = vec![0; CHUNK];
    while left > 0 {
        let n = left.min(CHUNK as u64) as usize;
        file.read_exact(&mut buf[..n]).await?;
        timeout(IDLE, send.write_all(&buf[..n])).await??;
        left -= n as u64;
    }
    send.finish()?;
    // The receiver checks the digest supplied in Ready.
    match timeout(IDLE, wire::read::<Transfer>(recv)).await?? {
        Transfer::Complete | Transfer::Rejected(_) => Ok(()),
        _ => anyhow::bail!("invalid download acknowledgement"),
    }
}

async fn reply(send: &mut SendStream, packet: Transfer) -> anyhow::Result<()> {
    timeout(IDLE, wire::write(send, &packet)).await?
}

pub(crate) async fn serve(
    shared: Shared,
    session: u32,
    mut send: SendStream,
    mut recv: RecvStream,
) -> anyhow::Result<()> {
    send.set_priority(-10)?;
    let result = match timeout(IDLE, wire::read::<Transfer>(&mut recv)).await {
        Ok(Ok(Transfer::Upload {
            channel,
            name,
            size,
            blake3,
        })) => {
            let info = FileInfo {
                id: 0,
                name,
                size,
                blake3,
            };
            upload(shared, session, channel, info, &mut send, &mut recv).await
        }
        Ok(Ok(Transfer::Download { channel, file })) => {
            match open_download(&shared, session, channel, file).await {
                Ok((file, info)) => {
                    // After Ready, an error frame would be interpreted as file bytes.
                    let sent =
                        timeout(MAX_TRANSFER, download(file, info, &mut send, &mut recv)).await;
                    if !matches!(sent, Ok(Ok(()))) {
                        let _ = send.reset(1u32.into());
                    }
                    return sent?;
                }
                Err(error) => Err(error),
            }
        }
        _ => Err(Failure::Invalid),
    };
    let packet = match result {
        Ok(()) => Transfer::Complete,
        Err(error) => Transfer::Rejected(error),
    };
    reply(&mut send, packet).await?;
    send.finish()?;
    Ok(())
}
