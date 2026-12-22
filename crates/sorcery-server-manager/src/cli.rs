use std::{
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Parser, Subcommand, ValueEnum};
use sorcery_proto::{
    admin::{Command, Reply, Stats},
    packets::{Ban, BanTarget, Member, PasswordChange, SessionId},
};
use sorcery_server::{
    ADMIN,
    storage::{Config, Preset, load_config},
};

#[derive(Parser)]
#[command(about = "Управление сервером SorceryVoice", version)]
struct Cli {
    /// Открыть консольное меню или выполнить команду
    #[arg(long, global = true)]
    cli: bool,
    /// Каталог профиля сервера
    #[arg(long, global = true, value_name = "PATH")]
    root: Option<PathBuf>,
    #[command(subcommand)]
    action: Option<Action>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Template {
    Clan,
    Friends,
    Esports,
    Empty,
}

#[derive(Args, Default)]
struct Settings {
    /// Название сервера
    #[arg(long)]
    name: Option<String>,
    /// Приветствие при входе
    #[arg(long)]
    welcome: Option<String>,
    /// Порт сервера
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
    port: Option<u16>,
    /// Число мест (8–1024)
    #[arg(long, value_parser = clap::value_parser!(u16).range(8..=1024))]
    slots: Option<u16>,
    /// Прочитать пароль из первой строки стандартного ввода
    #[arg(long)]
    password_stdin: bool,
    /// Включить проброс порта через UPnP
    #[arg(long)]
    upnp: bool,
}

impl Settings {
    fn apply(self, config: &mut Config) {
        let s = &mut config.settings;
        if let Some(name) = self.name {
            s.name = name;
        }
        if let Some(welcome) = self.welcome {
            s.welcome = welcome;
        }
        if let Some(port) = self.port {
            s.port = port;
        }
        if let Some(slots) = self.slots {
            s.slots = slots;
        }
        s.upnp |= self.upnp;
    }
}

#[derive(Args, Default)]
struct Init {
    /// Создать профиль без вопросов, используя значения по умолчанию
    #[arg(long)]
    yes: bool,
    /// Шаблон каналов (по умолчанию clan)
    #[arg(long, value_enum)]
    preset: Option<Template>,
    #[command(flatten)]
    settings: Settings,
}

#[derive(Args)]
struct Target {
    /// Номер сессии из status
    session: SessionId,
    /// Причина действия
    #[arg(long, default_value = "")]
    reason: String,
}

#[derive(Subcommand)]
enum Action {
    /// Создать профиль и получить первый ключ администратора
    Init(Init),
    /// Запустить сервер
    Start,
    /// Остановить сервер
    Stop,
    /// Перезапустить сервер
    Restart,
    /// Показать статистику и активные сессии
    Status,
    /// Показать журнал сервера
    Logs {
        /// Выводить новые записи до нажатия Ctrl+C
        #[arg(short, long)]
        follow: bool,
    },
    /// Отключить пользователя
    Kick(Target),
    /// Заблокировать пользователя бессрочно по UID
    Ban(Target),
    /// Назначить пользователя администратором
    GrantAdmin { session: SessionId },
    /// Выпустить одноразовый ключ группы
    Key {
        /// Номер группы (по умолчанию администраторы)
        #[arg(long, default_value_t = ADMIN)]
        group: u32,
    },
    /// Изменить только указанные настройки
    Configure {
        #[command(flatten)]
        settings: Settings,
        /// Снять пароль сервера
        #[arg(long, conflicts_with = "password_stdin")]
        remove_password: bool,
        /// Отключить автоматический проброс порта
        #[arg(long, conflicts_with = "upnp")]
        no_upnp: bool,
    },
    /// Сохранить резервную копию
    Export { archive: PathBuf },
    /// Восстановить архив в каталог --root и добавить профиль
    Import { archive: PathBuf },
    /// Показать зарегистрированные профили
    Profiles,
    /// Добавить существующий профиль из --root
    Add,
    /// Убрать профиль из списка, сохранив файлы
    Remove,
    /// Установить службу
    Install,
    /// Удалить службу
    Uninstall,
    /// Вывести описание службы
    Unit,
    /// Показать инструкции для межсетевого экрана
    Firewall,
    /// Проверить сетевые адреса
    Network {
        /// Запросить проброс порта через UPnP
        #[arg(long, alias = "upnp")]
        map: bool,
    },
    /// Удалить проброс порта UPnP
    Unmap,
}

pub fn run() -> Result<()> {
    let cli = Cli::parse_from(std::env::args_os());
    let root = match cli.root {
        Some(path) => path,
        None => crate::default_root()?,
    };
    match cli.action {
        Some(action) => execute(&root, action),
        None => menu(root),
    }
}

fn input(prompt: &str) -> Result<Option<String>> {
    eprint!("{prompt}");
    io::stderr().flush()?;
    let mut line = String::new();
    if io::stdin().read_line(&mut line)? == 0 {
        return Ok(None);
    }
    Ok(Some(line.trim_end_matches(['\r', '\n']).to_owned()))
}

fn ask(prompt: &str) -> Result<String> {
    input(prompt)?.context("Ввод прерван")
}

fn password() -> Result<String> {
    let value = if io::stdin().is_terminal() {
        rpassword::prompt_password("Пароль: ")?
    } else {
        ask("")?
    };
    ensure!((1..=256).contains(&value.len()), "Пароль: от 1 до 256 байт");
    Ok(value)
}

fn menu(mut root: PathBuf) -> Result<()> {
    loop {
        eprintln!(
            "\nПрофиль: {}\n\
             1 Создать    2 Запустить    3 Остановить    4 Перезапустить\n\
             5 Статус     6 Журнал       7 Профили       8 Сменить каталог\n\
             9 Сеть       0 Выход        help Список команд",
            root.display()
        );
        let Some(line) = input("Номер или команда: ")? else {
            return Ok(());
        };
        let action = match line.trim() {
            "" => continue,
            "0" | "exit" => return Ok(()),
            "1" => Action::Init(Init::default()),
            "2" => Action::Start,
            "3" => Action::Stop,
            "4" => Action::Restart,
            "5" => Action::Status,
            "6" => Action::Logs { follow: false },
            "7" => Action::Profiles,
            "8" => {
                let path = ask("Каталог профиля: ")?;
                if !path.is_empty() {
                    root = path.into();
                }
                continue;
            }
            "9" => Action::Network { map: false },
            command => {
                let args =
                    std::iter::once("sorcery-server-manager").chain(command.split_whitespace());
                match Cli::try_parse_from(args) {
                    Ok(cli) => {
                        if let Some(path) = cli.root {
                            root = path;
                        }
                        let Some(action) = cli.action else { continue };
                        action
                    }
                    Err(error) => {
                        error.print()?;
                        continue;
                    }
                }
            }
        };
        if let Err(error) = execute(&root, action) {
            eprintln!("Ошибка: {error:#}");
        }
    }
}

fn number(label: &str, default: u16, min: u16, max: u16) -> Result<u16> {
    loop {
        let line = ask(&format!("{label} [{default}]: "))?;
        if line.is_empty() {
            return Ok(default);
        }
        if let Ok(n) = line.trim().parse::<u16>() {
            if (min..=max).contains(&n) {
                return Ok(n);
            }
        }
        eprintln!("Введите число от {min} до {max}.");
    }
}

fn wizard(init: &mut Init, defaults: &Config) -> Result<()> {
    let s = &mut init.settings;
    let d = &defaults.settings;
    if s.name.is_none() {
        let name = ask(&format!("Название [{}]: ", d.name))?;
        if !name.is_empty() {
            s.name = Some(name);
        }
    }
    if s.welcome.is_none() {
        s.welcome = Some(ask("Приветствие [пусто]: ")?);
    }
    if s.port.is_none() {
        s.port = Some(number("Порт", d.port, 1, u16::MAX)?);
    }
    if s.slots.is_none() {
        s.slots = Some(number("Число мест", d.slots, 8, 1024)?);
    }
    while init.preset.is_none() {
        let line = ask("Шаблон: clan, friends, esports, empty [clan]: ")?;
        if line.is_empty() {
            break;
        }
        init.preset = Template::from_str(line.trim(), true).ok();
    }
    if !s.upnp {
        loop {
            match ask("Пробросить порт через UPnP? [д/Н]: ")?
                .trim()
                .to_lowercase()
                .as_str()
            {
                "д" | "да" | "y" | "yes" => {
                    s.upnp = true;
                    break;
                }
                "" | "н" | "нет" | "n" | "no" => break,
                _ => eprintln!("Введите «да» или «нет»."),
            }
        }
    }
    Ok(())
}

fn initialize(root: &Path, mut init: Init) -> Result<()> {
    let mut config = Config::default();
    let mut secret = init.settings.password_stdin.then(password).transpose()?;
    if !init.yes {
        eprintln!("Создание профиля: {}", root.display());
        wizard(&mut init, &config)?;
        if secret.is_none() {
            let prompt = "Пароль сервера (Enter — без пароля): ";
            let value = if io::stdin().is_terminal() {
                rpassword::prompt_password(prompt)?
            } else {
                ask(prompt)?
            };
            if !value.is_empty() {
                secret = Some(value);
            }
        }
    }
    let preset = match init.preset.unwrap_or(Template::Clan) {
        Template::Clan => Preset::Clan,
        Template::Friends => Preset::Friends,
        Template::Esports => Preset::Esports,
        Template::Empty => Preset::Empty,
    };
    init.settings.apply(&mut config);
    let port = config.settings.port;
    let upnp = config.settings.upnp;
    let key = crate::create(root, config, preset, secret.as_deref())?;
    eprintln!("Профиль создан. Сохраните первый ключ администратора:");
    println!("{key}");
    io::stdout().flush()?;
    if upnp {
        network(port, true);
    }
    Ok(())
}

fn network(port: u16, map: bool) {
    let info = crate::network::discover(port, map);
    if let Some(ip) = info.lan {
        eprintln!("Локальный адрес: {ip}:{port}");
    }
    if let Some(ip) = info.wan {
        eprintln!("Внешний адрес: {ip}:{port}");
    }
    if map {
        eprintln!(
            "Проброс UPnP: {}",
            if info.mapped {
                "готов"
            } else {
                "не выполнен"
            }
        );
    }
    if let Some(address) = info.address(port) {
        eprintln!("Адрес подключения: {address}");
    }
    for note in info.notes {
        eprintln!("{note}");
    }
}

fn status(root: &Path) -> Result<Stats> {
    match crate::request(root, Command::Status)? {
        Reply::Status(stats) => Ok(stats),
        _ => bail!("Сервер не вернул статистику"),
    }
}

fn moderate(
    root: &Path,
    session: SessionId,
    command: impl FnOnce(Member) -> Command,
) -> Result<()> {
    let member = status(root)?
        .online
        .into_iter()
        .find(|m| m.session == session)
        .with_context(|| format!("Нет активной сессии {session}"))?;
    ensure!(
        matches!(crate::request(root, command(member))?, Reply::Ok),
        "Действие не подтверждено"
    );
    eprintln!("Готово.");
    Ok(())
}

fn logs(root: &Path, follow: bool) -> Result<()> {
    let mut after = 0;
    loop {
        let Reply::Logs { cursor, lines } = crate::request(root, Command::Logs { after })? else {
            bail!("Сервер не вернул журнал");
        };
        let full = lines.len() == 512;
        for line in lines {
            println!("{line}");
        }
        io::stdout().flush()?;
        if !full || cursor <= after {
            if !follow {
                return Ok(());
            }
            thread::sleep(Duration::from_secs(1));
        }
        after = cursor;
    }
}

fn execute(root: &Path, action: Action) -> Result<()> {
    match action {
        Action::Init(init) => initialize(root, init)?,
        Action::Start | Action::Restart => {
            if matches!(action, Action::Restart) {
                crate::restart(root)?;
            } else {
                crate::start(root)?;
            }
            eprintln!("Сервер запущен.");
            let s = load_config(root)?.settings;
            if s.upnp {
                network(s.port, true);
            }
        }
        Action::Stop => {
            crate::stop(root)?;
            eprintln!("Сервер остановлен.");
        }
        Action::Status => {
            let stats = status(root)?;
            println!(
                "Время работы: {} с, память: {} байт, CPU: {} мЯ",
                stats.uptime_s, stats.rss_bytes, stats.cpu_millicores
            );
            println!(
                "Принято: {} байт, отправлено: {} байт",
                stats.rx_bytes, stats.tx_bytes
            );
            println!("В сети: {}", stats.online.len());
            for m in stats.online {
                println!(
                    "Сессия {}: {} (канал {}, группы {:?})",
                    m.session, m.nick, m.channel, m.groups
                );
            }
        }
        Action::Logs { follow } => logs(root, follow)?,
        Action::Kick(target) => moderate(root, target.session, |m| {
            Command::Kick(m.session, target.reason)
        })?,
        Action::Ban(target) => moderate(root, target.session, |m| {
            Command::Ban(Ban {
                target: BanTarget::User(m.uid),
                reason: target.reason,
                expires_unix_s: None,
            })
        })?,
        Action::GrantAdmin { session } => moderate(root, session, |m| Command::GrantAdmin(m.uid))?,
        Action::Key { group } => println!("{}", crate::issue(root, group)?),
        Action::Configure {
            settings,
            remove_password,
            no_upnp,
        } => {
            let mut config = load_config(root)?;
            let change = if settings.password_stdin {
                PasswordChange::Set(password()?)
            } else if remove_password {
                PasswordChange::Remove
            } else {
                PasswordChange::Keep
            };
            let old_port = config.settings.port;
            settings.apply(&mut config);
            if no_upnp {
                config.settings.upnp = false;
            }
            let changed_port = old_port != config.settings.port;
            crate::configure(root, config, change)?;
            eprintln!("Настройки сохранены.");
            if changed_port {
                eprintln!("Перезапустите сервер для смены порта.");
            }
        }
        Action::Export { archive } => crate::backup::export(root, &archive)?,
        Action::Import { archive } => {
            crate::backup::import(&archive, root)?;
            crate::register(root)?;
        }
        Action::Profiles => {
            for path in crate::profiles()? {
                println!("{}", path.display());
            }
        }
        Action::Add => crate::register(root)?,
        Action::Remove => crate::forget(root)?,
        Action::Install => println!("{}", crate::system::install(root)?),
        Action::Uninstall => println!("{}", crate::system::uninstall(root)?),
        Action::Unit => println!("{}", crate::system::unit(root)?),
        Action::Firewall => println!(
            "{}",
            crate::system::firewall(load_config(root)?.settings.port)?
        ),
        Action::Network { map } => network(load_config(root)?.settings.port, map),
        Action::Unmap => crate::network::unmap(load_config(root)?.settings.port)?,
    }
    Ok(())
}
