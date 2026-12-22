#![forbid(unsafe_code)]

use anyhow::{Context, Result, bail, ensure};
use sorcery_proto::paths::Paths;
use sorcery_server::{
    Server,
    storage::{self, Config, Preset},
};
use std::{
    env, fs,
    io::{self, BufRead, Read},
    path::{Path, PathBuf},
};

const HELP: &str = "\
Usage:
  sorcery-server init [--root DIR] [OPTIONS]
  sorcery-server [run] [--root DIR]
  sorcery-server --help | --version

The default root is servers/default under the SorceryVoice data directory.

Init options:
  --name NAME
  --welcome MSG
  --port PORT          Voice port (default: 9987)
  --admin-port PORT    Local admin port (0 selects a free port)
  --bind IP            Listen address (default: 0.0.0.0)
  --slots COUNT        Client limit (default: 32)
  --preset PRESET      clan (default), friends, esports, empty
  --password-stdin     Read one password line from standard input
  --upnp               Save UPnP preference for the server manager";

fn read_password() -> Result<String> {
    // Allow a 256-byte password plus CRLF, without buffering unbounded input.
    let mut line = String::new();
    io::stdin().lock().take(259).read_line(&mut line)?;
    if line.ends_with('\n') {
        line.pop();
        if line.ends_with('\r') {
            line.pop();
        }
    }
    ensure!(
        (1..=256).contains(&line.len()),
        "expected 1–256 password bytes"
    );
    Ok(line)
}

fn print_fingerprint(root: &Path) -> Result<()> {
    let path = root.join("cert.der");
    let cert = fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?;
    println!("Certificate fingerprint (BLAKE3): {}", blake3::hash(&cert));
    Ok(())
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<()> {
    let mut args = env::args_os().skip(1).peekable();
    let init = args.next_if(|arg| arg == "init").is_some();
    if !init {
        args.next_if(|arg| arg == "run");
    }
    let mut root = None;
    let mut config = Config::default();
    let mut preset = Preset::Clan;
    let mut password_stdin = false;

    while let Some(arg) = args.next() {
        let flag = arg.to_str().context("expected a UTF-8 option name")?;
        let mut value = || {
            args.next()
                .filter(|s| !s.as_encoded_bytes().starts_with(b"--"))
                .with_context(|| format!("missing value for {flag}"))
        };
        if flag == "--root" {
            let path = value()?;
            ensure!(!path.is_empty(), "empty --root directory");
            root = Some(PathBuf::from(path));
            continue;
        }
        let mut text = || {
            value()?
                .into_string()
                .map_err(|_| anyhow::anyhow!("expected UTF-8 for {flag}"))
        };
        match flag {
            "--help" | "-h" => {
                println!("{HELP}");
                return Ok(());
            }
            "--version" | "-V" => {
                println!("sorcery-server {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            _ if !init => bail!("unexpected argument {flag}; see --help"),
            "--name" => config.settings.name = text()?,
            "--welcome" => config.settings.welcome = text()?,
            "--port" => config.settings.port = text()?.parse().context("invalid --port")?,
            "--admin-port" => {
                config.admin_port = text()?.parse().context("invalid --admin-port")?;
            }
            "--bind" => config.bind = text()?.parse().context("invalid --bind IP address")?,
            "--slots" => config.settings.slots = text()?.parse().context("invalid --slots")?,
            "--preset" => {
                preset = match text()?.as_str() {
                    "clan" => Preset::Clan,
                    "friends" => Preset::Friends,
                    "esports" => Preset::Esports,
                    "empty" => Preset::Empty,
                    _ => bail!("expected --preset clan|friends|esports|empty"),
                };
            }
            "--password-stdin" => password_stdin = true,
            "--upnp" => config.settings.upnp = true,
            _ => bail!("unknown option {flag}; see --help"),
        }
    }

    let root = match root {
        Some(path) => path,
        None => Paths::discover()?.data.join("servers/default"),
    };
    if init {
        let password = password_stdin.then(read_password).transpose()?;
        let key = storage::init(&root, config, preset, password.as_deref())?;
        println!("First admin privilege key: {key}");
        if root.join("cert.der").try_exists()? {
            print_fingerprint(&root)?;
        }
        return Ok(());
    }

    loop {
        let server = Server::bind(&root).await?;
        println!("Listening on {}", server.addr());
        println!("Admin address: {}", server.admin_addr());
        print_fingerprint(&root)?;
        if !server.run().await? {
            return Ok(());
        }
    }
}
