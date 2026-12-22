//! Local manager IPC: one challenge, authenticated command and reply per connection.
use crate::{ADMIN, Shared, State, storage};
use anyhow::{Context, Result, ensure};
use rand_core::{OsRng, RngCore};
use sorcery_proto::{
    admin::{AdminKey, Challenge, Command, Reply, Stats, envelope_size},
    codec::Packet,
    packets::{Failure, PasswordChange},
};
use std::{net::SocketAddr, sync::Arc, time::Duration};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::{JoinSet, spawn_blocking},
    time::timeout,
};

const MAX_CLIENTS: usize = 8;
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
const BACKUP_TIMEOUT: Duration = Duration::from_secs(300);

fn deadline(cmd: &Command) -> Duration {
    if matches!(cmd, Command::PrepareBackup) {
        BACKUP_TIMEOUT
    } else {
        COMMAND_TIMEOUT
    }
}

async fn read_frame<T: Packet>(stream: &mut TcpStream) -> Result<Vec<u8>> {
    let mut prefix = [0; 4];
    stream.read_exact(&mut prefix).await?;
    let size = envelope_size::<T>(&prefix)?;
    let mut frame = vec![0; size];
    frame[..4].copy_from_slice(&prefix);
    stream.read_exact(&mut frame[4..]).await?;
    Ok(frame)
}

/// A lost reply can follow a committed change; never retry mutations automatically.
pub async fn request(addr: SocketAddr, key: &AdminKey, cmd: &Command) -> Result<Reply> {
    ensure!(addr.ip().is_loopback(), "admin IPC requires loopback");
    let (mut stream, pending) = timeout(IO_TIMEOUT, async {
        let mut stream = TcpStream::connect(addr).await?;
        let mut challenge = [0; 32];
        stream.read_exact(&mut challenge).await?;
        let (frame, pending) = key.request(&challenge, cmd)?;
        stream.write_all(&frame).await?;
        Ok::<_, anyhow::Error>((stream, pending))
    })
    .await
    .context("admin handshake timed out")??;
    let frame = timeout(deadline(cmd) + IO_TIMEOUT, read_frame::<Reply>(&mut stream))
        .await
        .context("admin reply timed out")??;
    Ok(pending.finish(key, &frame)?)
}

pub(crate) async fn serve(listener: TcpListener, shared: Shared, key: AdminKey) -> Result<()> {
    ensure!(
        listener.local_addr()?.ip().is_loopback(),
        "admin IPC requires loopback"
    );
    let key = Arc::new(key);
    let mut stop = shared.stop.subscribe();
    let mut clients = JoinSet::new();
    let mut system = System::new();
    let mut sample = tokio::time::interval(Duration::from_secs(1));
    sample.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    sample.tick().await;
    let mut usage = process_usage(&mut system);
    while stop.borrow_and_update().is_none() {
        tokio::select! {
            _ = stop.changed() => break,
            _ = sample.tick() => usage = process_usage(&mut system),
            Some(_) = clients.join_next(), if !clients.is_empty() => {}
            accepted = listener.accept(), if clients.len() < MAX_CLIENTS => {
                let (stream, peer) = accepted?;
                if peer.ip().is_loopback() {
                    clients.spawn(handle(stream, shared.clone(), key.clone(), usage));
                }
            }
        }
    }
    Ok(())
}

// Keep the previous sample: sysinfo calculates CPU usage from two measurements.
fn process_usage(system: &mut System) -> (u64, u32) {
    let pid = Pid::from_u32(std::process::id());
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing().with_cpu().with_memory(),
    );
    system.process(pid).map_or((0, 0), |p| {
        (p.memory(), (p.cpu_usage() * 10.0).round() as u32)
    })
}

async fn handle(
    mut stream: TcpStream,
    shared: Shared,
    key: Arc<AdminKey>,
    usage: (u64, u32),
) -> Result<()> {
    let challenge = Challenge::fresh()?;
    let frame = timeout(IO_TIMEOUT, async {
        stream.write_all(challenge.bytes()).await?;
        read_frame::<Command>(&mut stream).await
    })
    .await??;
    let (cmd, responder) = challenge.accept(&key, &frame)?;
    let stop = match cmd {
        Command::Shutdown => Some(false),
        Command::Restart => Some(true),
        _ => None,
    };
    let reply = match timeout(deadline(&cmd), dispatch(&shared, cmd, usage)).await {
        Ok(Ok(reply)) => reply,
        Ok(Err(failure)) => Reply::Failed(failure),
        Err(_) => Reply::Failed(Failure::Internal),
    };
    let response = responder.respond(&key, &reply)?;
    timeout(IO_TIMEOUT, stream.write_all(&response)).await??;
    if let Some(restart) = stop {
        shared.stop.send_replace(Some(restart));
    }
    Ok(())
}

async fn dispatch(shared: &Shared, cmd: Command, usage: (u64, u32)) -> Result<Reply, Failure> {
    match cmd {
        Command::Shutdown | Command::Restart => Ok(Reply::Ok),
        Command::Status => {
            let state = shared.state.lock().await;
            let mut stats = Stats {
                uptime_s: shared.started.elapsed().as_secs(),
                rss_bytes: usage.0,
                cpu_millicores: usage.1,
                rx_bytes: state.rx,
                tx_bytes: state.tx,
                online: Vec::with_capacity(state.users.len()),
            };
            for user in state.users.values() {
                let conn = user.conn.stats();
                stats.rx_bytes = stats.rx_bytes.saturating_add(conn.udp_rx.bytes);
                stats.tx_bytes = stats.tx_bytes.saturating_add(conn.udp_tx.bytes);
                stats.online.push(user.member.clone());
            }
            Ok(Reply::Status(stats))
        }
        Command::Logs { after } => {
            let state = shared.state.lock().await;
            let mut cursor = after;
            let mut lines = Vec::new();
            for (id, line) in state.logs.iter().filter(|(id, _)| *id > after).take(512) {
                cursor = *id;
                let mut end = line.len().min(4096);
                while !line.is_char_boundary(end) {
                    end -= 1;
                }
                lines.push(line[..end].to_owned());
            }
            Ok(Reply::Logs { cursor, lines })
        }
        Command::Configure(settings, change) => {
            // Argon2 must not stall voice traffic or hold the state lock.
            let password = match change {
                PasswordChange::Keep => None,
                PasswordChange::Remove => Some(None),
                PasswordChange::Set(value) => {
                    let hash = spawn_blocking(move || storage::hash_password(&value))
                        .await
                        .map_err(|_| Failure::Internal)?
                        .map_err(|_| Failure::Internal)?;
                    Some(Some(hash))
                }
            };
            mutate(shared, move |state| {
                let mut next = state.config.clone();
                next.settings = settings;
                if let Some(hash) = password {
                    next.password_hash = hash;
                }
                storage::save_config(&state.root, &next).map_err(|_| Failure::Internal)?;
                state.config = next;
                state.log("Server settings updated".into());
                Ok(Reply::Ok)
            })
            .await
        }
        Command::Kick(id, reason) => {
            mutate(shared, move |state| {
                state.kick(id, &reason)?;
                Ok(Reply::Ok)
            })
            .await
        }
        Command::Ban(ban) => {
            mutate(shared, move |state| {
                state.ban(ban)?;
                Ok(Reply::Ok)
            })
            .await
        }
        Command::Unban(id) => {
            mutate(shared, move |state| {
                let mut next = state.catalog.clone();
                next.bans.remove(&id).ok_or(Failure::NotFound)?;
                state.commit(next)?;
                state.log(format!("Removed ban {id}"));
                Ok(Reply::Ok)
            })
            .await
        }
        Command::GrantAdmin(uid) => {
            mutate(shared, move |state| {
                state.grant(uid, ADMIN)?;
                Ok(Reply::Ok)
            })
            .await
        }
        Command::IssueKey(group) => {
            mutate(shared, move |state| {
                if !state.catalog.groups.contains_key(&group) {
                    return Err(Failure::NotFound);
                }
                let mut next = state.catalog.clone();
                let key = storage::issue_key(&mut next, group).map_err(|_| Failure::Internal)?;
                state.commit(next)?;
                state.log(format!("Issued privilege key for group {group}"));
                Ok(Reply::PrivilegeKey(key))
            })
            .await
        }
        Command::PrepareBackup => {
            mutate(shared, |state| {
                let mut bytes = [0; 8];
                OsRng
                    .try_fill_bytes(&mut bytes)
                    .map_err(|_| Failure::Internal)?;
                let snapshot_id = u64::from_le_bytes(bytes);
                let snapshots = state.root.join("snapshots");
                std::fs::create_dir_all(&snapshots).map_err(|_| Failure::Internal)?;
                let dest = snapshots.join(snapshot_id.to_string());
                state.store.snapshot(&dest).map_err(|e| {
                    state.log(format!("Snapshot failed: {e}"));
                    Failure::Internal
                })?;
                state.log(format!("Prepared snapshot {snapshot_id}"));
                Ok(Reply::BackupReady { snapshot_id })
            })
            .await
        }
    }
}

// Wait asynchronously for exclusive access, then keep disk I/O off Tokio workers.
async fn mutate(
    shared: &Shared,
    operation: impl FnOnce(&mut State) -> Result<Reply, Failure> + Send + 'static,
) -> Result<Reply, Failure> {
    let mut state = shared.state.clone().lock_owned().await;
    spawn_blocking(move || operation(&mut state))
        .await
        .map_err(|_| Failure::Internal)?
}
