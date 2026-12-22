use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sorcery_proto::{
    admin::{AdminKey, Command, Reply},
    packets::PasswordChange,
    paths::Paths,
};
use sorcery_server::{
    admin,
    storage::{self, Config, Preset, Store},
};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    process::{Command as Process, Stdio},
    thread,
    time::{Duration, Instant},
};

#[derive(Default, Serialize, Deserialize)]
struct Registry {
    profiles: Vec<PathBuf>,
}

pub fn default_root() -> Result<PathBuf> {
    Ok(Paths::discover()?.data.join("servers/default"))
}

fn registry(edit: impl FnOnce(&mut Vec<PathBuf>) -> Result<bool>) -> Result<Vec<PathBuf>> {
    let paths = Paths::discover()?;
    paths.create()?;
    let path = paths.config.join("manager.toml");
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(paths.config.join("manager.lock"))?;
    fs2::FileExt::lock_exclusive(&lock)?;
    let mut registry: Registry = match fs::read_to_string(&path) {
        Ok(s) => toml::from_str(&s).context("Не удалось прочитать manager.toml")?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Registry::default(),
        Err(e) => return Err(e.into()),
    };
    if edit(&mut registry.profiles)? {
        let mut tmp = tempfile::NamedTempFile::new_in(&paths.config)?;
        tmp.write_all(toml::to_string_pretty(&registry)?.as_bytes())?;
        tmp.as_file().sync_all()?;
        tmp.persist(&path)?;
    }
    Ok(registry.profiles)
}

pub fn profiles() -> Result<Vec<PathBuf>> {
    registry(|_| Ok(false))
}

pub fn register(root: &Path) -> Result<()> {
    let path = root.canonicalize()?;
    storage::load_config(&path)?;
    for file in ["admin.key", "server.db", "key.der", "cert.der"] {
        ensure!(path.join(file).is_file(), "Нет файла профиля: {file}");
    }
    registry(|all| {
        if all.contains(&path) {
            return Ok(false);
        }
        all.push(path);
        Ok(true)
    })?;
    Ok(())
}

pub fn forget(root: &Path) -> Result<()> {
    let path = root.canonicalize().unwrap_or(std::path::absolute(root)?);
    registry(|all| {
        let before = all.len();
        all.retain(|p| p != &path);
        ensure!(before != all.len(), "Профиль не найден");
        Ok(true)
    })?;
    Ok(())
}

pub fn create(
    root: &Path,
    config: Config,
    preset: Preset,
    password: Option<&str>,
) -> Result<String> {
    ensure!(config.settings.port != 0, "Задайте UDP-порт от 1 до 65535");
    let token = storage::init(root, config, preset, password)?;
    // Never lose the one-time token to a subsequent registry write failure.
    if let Err(e) = register(root) {
        eprintln!("Профиль создан, добавьте папку вручную: {e:#}");
    }
    Ok(token)
}

pub fn server_exe() -> Result<PathBuf> {
    let path = match std::env::var_os("SORCERY_SERVER_BIN") {
        Some(path) => PathBuf::from(path),
        None => std::env::current_exe()?
            .with_file_name(format!("sorcery-server{}", std::env::consts::EXE_SUFFIX)),
    };
    ensure!(
        path.is_file(),
        "Поместите sorcery-server рядом с менеджером или задайте SORCERY_SERVER_BIN: {}",
        path.display()
    );
    Ok(path.canonicalize()?)
}

pub fn request(root: &Path, command: Command) -> Result<Reply> {
    let address = fs::read_to_string(root.join("admin.addr"))
        .context("Нет адреса IPC. Сервер запущен?")?
        .trim()
        .parse()?;
    let bytes = fs::read(root.join("admin.key"))?;
    let key = AdminKey::new(
        bytes
            .as_slice()
            .try_into()
            .context("Неверная длина admin.key")?,
    );
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let reply = rt.block_on(admin::request(address, &key, &command))?;
    if let Reply::Failed(reason) = reply {
        bail!("Сервер отклонил команду: {reason:?}");
    }
    Ok(reply)
}

/// Never infer exclusive offline access from a failed socket request.
pub(crate) fn offline(root: &Path) -> Result<Option<File>> {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join("profile.lock"))?;
    match fs2::FileExt::try_lock_exclusive(&file) {
        Ok(()) => Ok(Some(file)),
        Err(e) if e.raw_os_error() == fs2::lock_contended_error().raw_os_error() => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn start(root: &Path) -> Result<()> {
    let root = root.canonicalize()?;
    storage::load_config(&root)?;
    ensure!(
        offline(&root)?.is_some(),
        "Сервер уже запущен или профиль занят"
    );
    let mut process = Process::new(server_exe()?);
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("server.log"))?;
    process
        .arg("run")
        .arg("--root")
        .arg(&root)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        process.creation_flags(0x08000000);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        process.process_group(0);
    }
    let mut child = process
        .spawn()
        .context("Не удалось запустить sorcery-server")?;
    let start = Instant::now();
    loop {
        if let Some(code) = child.try_wait()? {
            bail!(
                "Сервер завершился ({code}). Проверьте {}",
                root.join("server.log").display()
            );
        }
        if root.join("admin.addr").exists()
            && matches!(request(&root, Command::Status), Ok(Reply::Status(_)))
        {
            thread::spawn(move || {
                let _ = child.wait();
            });
            return Ok(());
        }
        if start.elapsed() > Duration::from_secs(12) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("Сервер не подтвердил запуск. Проверьте server.log");
        }
        thread::sleep(Duration::from_millis(60));
    }
}

pub fn stop(root: &Path) -> Result<()> {
    ensure!(
        matches!(request(root, Command::Shutdown)?, Reply::Ok),
        "Неожиданный ответ на Shutdown"
    );
    let start = Instant::now();
    while offline(root)?.is_none() {
        ensure!(
            start.elapsed() < Duration::from_secs(15),
            "Сервер всё ещё удерживает профиль"
        );
        thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

pub fn restart(root: &Path) -> Result<()> {
    let previous = fs::metadata(root.join("admin.addr"))?.modified()?;
    let old_addr = fs::read_to_string(root.join("admin.addr"))?;
    ensure!(
        matches!(request(root, Command::Restart)?, Reply::Ok),
        "Неожиданный ответ на Restart"
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut changed = false;
    loop {
        thread::sleep(Duration::from_millis(80));
        let addr = root.join("admin.addr");
        changed |= fs::metadata(&addr).and_then(|m| m.modified()).ok() != Some(previous)
            || fs::read_to_string(&addr).ok().as_ref() != Some(&old_addr);
        if changed && matches!(request(root, Command::Status), Ok(Reply::Status(_))) {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "Не удалось подтвердить перезапуск. Проверьте server.log"
        );
    }
}

pub fn configure(root: &Path, mut config: Config, change: PasswordChange) -> Result<()> {
    ensure!(config.settings.port != 0, "Неверный UDP-порт");
    if let Some(_guard) = offline(root)? {
        config.password_hash = match change {
            PasswordChange::Keep => storage::load_config(root)?.password_hash,
            PasswordChange::Remove => None,
            PasswordChange::Set(value) => Some(storage::hash_password(&value)?),
        };
        storage::save_config(root, &config)
    } else {
        ensure!(
            matches!(
                request(root, Command::Configure(config.settings, change))?,
                Reply::Ok
            ),
            "Неожиданный ответ на Configure"
        );
        Ok(())
    }
}

pub fn issue(root: &Path, group: u32) -> Result<String> {
    if offline(root)?.is_some() {
        let (mut store, mut catalog) = Store::maintenance(root)?;
        let token = storage::issue_key(&mut catalog, group)?;
        store.save(&catalog)?;
        Ok(token)
    } else {
        match request(root, Command::IssueKey(group))? {
            Reply::PrivilegeKey(key) => Ok(key),
            _ => bail!("Сервер не вернул ключ"),
        }
    }
}
