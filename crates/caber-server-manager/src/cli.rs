use std::{
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use caber_proto::{
    admin::{Command, Reply, Stats},
    packets::{Ban, BanTarget, Member, PasswordChange, SessionId},
};
use caber_server::{
    ADMIN,
    storage::{Config, Preset, load_config},
};
use clap::{Args, Parser, Subcommand, ValueEnum};

#[derive(Parser)]
#[command(about = "Manage Caber server", version)]
struct Cli {
    /// Open interactive CLI menu or run a command
    #[arg(long, global = true)]
    cli: bool,
    /// Server profile directory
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
    /// Server name
    #[arg(long)]
    name: Option<String>,
    /// Welcome message on join
    #[arg(long)]
    welcome: Option<String>,
    /// Server port
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
    port: Option<u16>,
    /// Slot count (8–1024)
    #[arg(long, value_parser = clap::value_parser!(u16).range(8..=1024))]
    slots: Option<u16>,
    /// Read password from the first line of stdin
    #[arg(long)]
    password_stdin: bool,
    /// Enable UPnP port forwarding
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
    /// Create profile non-interactively using defaults
    #[arg(long)]
    yes: bool,
    /// Channel preset (default: clan)
    #[arg(long, value_enum)]
    preset: Option<Template>,
    #[command(flatten)]
    settings: Settings,
}

#[derive(Args)]
struct Target {
    /// Session ID from status
    session: SessionId,
    /// Reason for the action
    #[arg(long, default_value = "")]
    reason: String,
}

#[derive(Subcommand)]
enum Action {
    /// Create a profile and issue the first admin key
    Init(Init),
    /// Start the server
    Start,
    /// Stop the server
    Stop,
    /// Restart the server
    Restart,
    /// Show statistics and active sessions
    Status,
    /// Show server logs
    Logs {
        /// Stream new log entries until Ctrl+C
        #[arg(short, long)]
        follow: bool,
    },
    /// Kick a user
    Kick(Target),
    /// Permanently ban a user by UID
    Ban(Target),
    /// Grant server admin to a user
    GrantAdmin { session: SessionId },
    /// Issue a one-time group privilege key
    Key {
        /// Group ID (default: admins)
        #[arg(long, default_value_t = ADMIN)]
        group: u32,
    },
    /// Update only the specified settings
    Configure {
        #[command(flatten)]
        settings: Settings,
        /// Remove the server password
        #[arg(long, conflicts_with = "password_stdin")]
        remove_password: bool,
        /// Disable automatic port forwarding
        #[arg(long, conflicts_with = "upnp")]
        no_upnp: bool,
    },
    /// Export a backup archive
    Export { archive: PathBuf },
    /// Restore an archive into --root and register the profile
    Import { archive: PathBuf },
    /// List registered profiles
    Profiles,
    /// Register an existing profile at --root
    Add,
    /// Remove a profile from the list without deleting files
    Remove,
    /// Install the system service
    Install,
    /// Uninstall the system service
    Uninstall,
    /// Print the service unit definition
    Unit,
    /// Show firewall instructions
    Firewall,
    /// Check network addresses
    Network {
        /// Request UPnP port forwarding
        #[arg(long, alias = "upnp")]
        map: bool,
    },
    /// Remove UPnP port forwarding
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
    input(prompt)?.context("Input interrupted")
}

fn password() -> Result<String> {
    let value = if io::stdin().is_terminal() {
        rpassword::prompt_password("Password: ")?
    } else {
        ask("")?
    };
    ensure!(
        (1..=256).contains(&value.len()),
        "Password must be 1 to 256 bytes"
    );
    Ok(value)
}

fn menu(mut root: PathBuf) -> Result<()> {
    loop {
        eprintln!(
            "\nProfile: {}\n\
             1 Create     2 Start        3 Stop          4 Restart\n\
             5 Status     6 Logs         7 Profiles      8 Change directory\n\
             9 Network    0 Exit         help Command list",
            root.display()
        );
        let Some(line) = input("Number or command: ")? else {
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
                let path = ask("Profile directory: ")?;
                if !path.is_empty() {
                    root = path.into();
                }
                continue;
            }
            "9" => Action::Network { map: false },
            command => {
                let args =
                    std::iter::once("caber-server-manager").chain(command.split_whitespace());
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
            eprintln!("Error: {error:#}");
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
        eprintln!("Enter a number from {min} to {max}.");
    }
}

fn wizard(init: &mut Init, defaults: &Config) -> Result<()> {
    let s = &mut init.settings;
    let d = &defaults.settings;
    if s.name.is_none() {
        let name = ask(&format!("Name [{}]: ", d.name))?;
        if !name.is_empty() {
            s.name = Some(name);
        }
    }
    if s.welcome.is_none() {
        s.welcome = Some(ask("Welcome [empty]: ")?);
    }
    if s.port.is_none() {
        s.port = Some(number("Port", d.port, 1, u16::MAX)?);
    }
    if s.slots.is_none() {
        s.slots = Some(number("Slots", d.slots, 8, 1024)?);
    }
    while init.preset.is_none() {
        let line = ask("Preset: clan, friends, esports, empty [clan]: ")?;
        if line.is_empty() {
            break;
        }
        init.preset = Template::from_str(line.trim(), true).ok();
    }
    if !s.upnp {
        loop {
            match ask("Forward port via UPnP? [y/N]: ")?
                .trim()
                .to_lowercase()
                .as_str()
            {
                "y" | "yes" => {
                    s.upnp = true;
                    break;
                }
                "" | "n" | "no" => break,
                _ => eprintln!("Enter \"yes\" or \"no\"."),
            }
        }
    }
    Ok(())
}

fn initialize(root: &Path, mut init: Init) -> Result<()> {
    let mut config = Config::default();
    let mut secret = init.settings.password_stdin.then(password).transpose()?;
    if !init.yes {
        eprintln!("Creating profile: {}", root.display());
        wizard(&mut init, &config)?;
        if secret.is_none() {
            let prompt = "Server password (Enter for none): ";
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
    eprintln!("Profile created. Save the initial admin key:");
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
        eprintln!("LAN address: {ip}:{port}");
    }
    if let Some(ip) = info.wan {
        eprintln!("WAN address: {ip}:{port}");
    }
    if map {
        eprintln!(
            "UPnP forwarding: {}",
            if info.mapped { "active" } else { "not mapped" }
        );
    }
    if let Some(address) = info.address(port) {
        eprintln!("Connect address: {address}");
    }
    for note in info.notes {
        eprintln!("{note}");
    }
}

fn status(root: &Path) -> Result<Stats> {
    match crate::request(root, Command::Status)? {
        Reply::Status(stats) => Ok(stats),
        _ => bail!("Server did not return status"),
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
        .with_context(|| format!("No active session {session}"))?;
    ensure!(
        matches!(crate::request(root, command(member))?, Reply::Ok),
        "Action was not confirmed"
    );
    eprintln!("Done.");
    Ok(())
}

fn logs(root: &Path, follow: bool) -> Result<()> {
    let mut after = 0;
    loop {
        let Reply::Logs { cursor, lines } = crate::request(root, Command::Logs { after })? else {
            bail!("Server did not return logs");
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
            eprintln!("Server started.");
            let s = load_config(root)?.settings;
            if s.upnp {
                network(s.port, true);
            }
        }
        Action::Stop => {
            crate::stop(root)?;
            eprintln!("Server stopped.");
        }
        Action::Status => {
            let stats = status(root)?;
            println!(
                "Uptime: {} s, RAM: {} bytes, CPU: {} mCores",
                stats.uptime_s, stats.rss_bytes, stats.cpu_millicores
            );
            println!("RX: {} bytes, TX: {} bytes", stats.rx_bytes, stats.tx_bytes);
            println!("Online: {}", stats.online.len());
            for m in stats.online {
                println!(
                    "Session {}: {} (channel {}, groups {:?})",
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
            eprintln!("Settings saved.");
            if changed_port {
                eprintln!("Restart the server for the port change to take effect.");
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
