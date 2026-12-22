#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod desktop;
mod gui;
use anyhow::{Context, Result, bail, ensure};
use caber_audio::{
    device::{self, DeviceOptions},
    dsp::Activation,
    mixer::Level,
    worker,
};
use caber_client::{
    hub::{Hub, Update},
    media::Media,
    profile::{self, Bookmark, Preferences},
    session::Event,
};
use caber_proto::{
    identity::Uid,
    packets::{ClientPacket as C, ServerPacket as S, *},
    paths::Paths,
};
use clap::{Parser, ValueEnum};
use desktop::Action;
use std::{
    io::BufRead,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{sync::mpsc, task::JoinSet};

#[derive(Clone, Copy, PartialEq, ValueEnum, serde::Serialize, serde::Deserialize)]
enum Mode {
    Ptt,
    Vad,
    Continuous,
}
#[derive(Parser)]
#[command(
    version,
    about = "Caber — QUIC and Opus. For in-session commands: /help"
)]
struct Args {
    /// Terminal mode
    #[arg(long, conflicts_with = "gui")]
    cli: bool,
    /// Connect using the TeamSpeak 3 protocol (tsclientlib)
    #[arg(long)]
    ts3: bool,
    /// Open the GUI client with the specified servers
    #[arg(long)]
    gui: bool,
    /// Address or @bookmark name; separate multiple servers with spaces
    servers: Vec<String>,
    #[arg(long)]
    nick: Option<String>,
    /// Server public cert.der
    #[arg(long, conflicts_with = "pin")]
    cert: Option<PathBuf>,
    /// BLAKE3 hash of cert.der, 64 hex characters
    #[arg(long)]
    pin: Option<String>,
    #[arg(long)]
    save: Option<String>,
    #[arg(long)]
    identity: Option<PathBuf>,
    #[arg(long)]
    export_identity: Option<PathBuf>,
    #[arg(long)]
    password: bool,
    #[arg(long)]
    devices: bool,
    #[arg(long)]
    input: Option<String>,
    #[arg(long)]
    output: Option<String>,
    #[arg(long)]
    no_audio: bool,
    #[arg(long)]
    no_desktop: bool,
    #[arg(long)]
    ptt: Option<String>,
    #[arg(long, value_enum)]
    mode: Option<Mode>,
    #[arg(long)]
    no_denoise: bool,
}

fn main() -> Result<()> {
    let args = Args::parse();
    if args.gui
        || (!args.cli
            && args.servers.is_empty()
            && !args.devices
            && args.export_identity.is_none()
            && !args.password)
    {
        return gui::run(args);
    }
    #[cfg(all(windows, not(debug_assertions)))]
    {
        use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        // SAFETY: AttachConsole takes a process identifier, no borrowed handles.
        unsafe {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(run(args))
}

fn clean(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}
fn help() {
    println!(
        "Text without / is sent to the channel. Commands:
/servers | /switch ID | /close | /quit | /list | /status | /devices
/join ID [password] | /subscribe ID | /unsubscribe ID | /nick name | /key key
/server text | /msg SESSION text | /poke SESSION text | /info SESSION
/mute | /deafen | /away | /ptt on|off | /mode ptt|vad|continuous
/vad -40 | /denoise on|off | /monitor on|off | /volume SESSION 0..200
/whisper user SESSION | /whisper channel ID | /whisper group ID | /whisper off
/files | /upload path | /download ID path | /delete ID | /kick SESSION reason
/ban SESSION reason | /bans | /unban ID | /move SESSION CHANNEL | /talk SESSION on|off"
    );
}
fn devices() {
    for host in device::hosts() {
        match device::list_devices(host) {
            Ok(list) => {
                for d in list {
                    println!(
                        "{}  {}  input={} output={}",
                        d.id, d.name, d.input, d.output
                    );
                }
            }
            Err(e) => eprintln!("{host:?}: {e}"),
        }
    }
}
fn split(s: &str) -> (&str, &str) {
    s.split_once(' ')
        .map_or((s, ""), |(a, b)| (a, b.trim_start()))
}
fn enabled(s: &str) -> Result<bool> {
    match s {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => bail!("on or off"),
    }
}
fn audio(h: &mut Hub) -> Result<&mut Media> {
    h.media.as_mut().context("Audio is disabled")
}
fn action(h: &mut Hub, a: Action) -> Result<bool> {
    let mut status = h.status;
    match a {
        Action::Restore | Action::TrayReady => {}
        Action::Quit => return Ok(true),
        Action::Ptt(pressed) => {
            if h.active.is_some() {
                let media = audio(h)?;
                media.controls.ptt = pressed;
                h.tick()?;
            }
        }
        Action::Mute | Action::Deafen | Action::Away => {
            match a {
                Action::Mute => status.muted = !status.muted,
                Action::Deafen => status.deafened = !status.deafened,
                Action::Away => status.away = !status.away,
                _ => {}
            }
            h.set_status(status)?;
            println!("{status:?}");
        }
        Action::Next => {
            let id = h
                .sessions
                .keys()
                .find(|&&id| Some(id) > h.active)
                .or_else(|| h.sessions.keys().next())
                .copied()
                .context("No connections")?;
            h.select(id)?;
            println!("Active #{id}");
        }
    }
    Ok(false)
}

fn command(
    line: &str,
    h: &mut Hub,
    jobs: &mut JoinSet<Result<String>>,
    prefs: &mut Preferences,
    dir: &Path,
) -> Result<bool> {
    let (cmd, arg) = split(line);
    let (first, rest) = split(arg);
    match cmd {
        "/quit" => return Ok(true),
        "/help" => {
            help();
            return Ok(false);
        }
        "/devices" => {
            tokio::task::spawn_blocking(devices);
            return Ok(false);
        }
        "/servers" => {
            for (id, s) in &h.sessions {
                println!(
                    "{} #{id} {}",
                    if Some(*id) == h.active { "*" } else { " " },
                    s.state.name
                );
            }
            return Ok(false);
        }
        "/switch" => {
            h.select(arg.parse()?)?;
            return Ok(false);
        }
        "/close" => {
            h.remove(h.active.context("No active server")?)?;
            return Ok(false);
        }
        "/mute" => return action(h, Action::Mute),
        "/deafen" => return action(h, Action::Deafen),
        "/ptt" => return action(h, Action::Ptt(enabled(arg)?)),
        "/away" => {
            h.set_status(Status {
                away: !h.status.away,
                ..h.status
            })?;
            return Ok(false);
        }
        "/mode" | "/monitor" | "/denoise" | "/vad" => {
            let m = audio(h)?;
            match cmd {
                "/mode" => {
                    m.controls.capture.activation = match arg {
                        "ptt" => Activation::PushToTalk,
                        "vad" => Activation::Vad,
                        "continuous" => Activation::Continuous,
                        _ => bail!("ptt, vad, or continuous"),
                    }
                }
                "/monitor" => m.controls.monitor = enabled(arg)?,
                "/denoise" => m.controls.capture.denoise = enabled(arg)?,
                _ => {
                    let db = arg.parse::<f32>()?;
                    ensure!((-90.0..=0.).contains(&db), "Threshold -90..0");
                    m.controls.capture.open_dbfs = db;
                    m.controls.capture.close_dbfs = db - 8.;
                }
            }
            m.release()?;
            h.tick()?;
            return Ok(false);
        }
        "/whisper" => {
            let target = match first {
                "off" => None,
                "user" => Some(WhisperTarget::User(
                    h.current()?
                        .state
                        .members
                        .get(&rest.parse()?)
                        .context("Member not found")?
                        .uid,
                )),
                "channel" => Some(WhisperTarget::Channel(rest.parse()?)),
                "group" => Some(WhisperTarget::Group(rest.parse()?)),
                _ => bail!("user, channel, group, or off"),
            };
            audio(h)?.release()?;
            let id = 1;
            let route = target.as_ref().map(|_| id);
            if let Err(e) = h.current()?.command(C::WhisperList {
                id,
                targets: target.into_iter().collect(),
            }) {
                h.set_status(Status {
                    muted: true,
                    ..h.status
                })?;
                return Err(e);
            }
            audio(h)?.whisper = route;
            h.tick()?;
            return Ok(false);
        }
        "/volume" => {
            let uid = h
                .current()?
                .state
                .members
                .get(&first.parse()?)
                .context("Member not found")?
                .uid;
            let percent = rest.parse()?;
            ensure!(percent <= 200, "0..200");
            audio(h)?.volume(
                uid,
                Level {
                    percent,
                    muted: percent == 0,
                },
            )?;
            prefs.volume.insert(uid.to_string(), percent);
            prefs.save(dir)?;
            return Ok(false);
        }
        "/status" => {
            let stats = h.current()?.stats();
            println!(
                "RTT {:?}  RX {} TX {}  loss {}/{}  {:?}",
                stats.rtt,
                stats.rx_bytes,
                stats.tx_bytes,
                stats.lost_packets,
                stats.sent_packets,
                h.status
            );
            if let Some(m) = &h.media {
                println!("dBFS / errors / drops: {:?}", m.metrics());
            }
            return Ok(false);
        }
        _ => {}
    }
    let s = h.current()?;
    let channel = s.state.me().context("No channel")?.channel;
    let packet = match cmd {
        "/list" => {
            for room in s.state.channels.values() {
                println!("#{} {} / {} kbps", room.id, room.name, room.bitrate_kbps);
                for m in s.state.members.values().filter(|m| m.channel == room.id) {
                    println!("  {} {} {} {:?}", m.session, m.nick, m.uid, m.status);
                }
            }
            return Ok(false);
        }
        "/join" => C::Join {
            channel: first.parse()?,
            password: (!rest.is_empty()).then(|| rest.into()),
        },
        "/subscribe" | "/unsubscribe" => C::Subscribe(arg.parse()?, cmd == "/subscribe"),
        "/nick" => C::Rename(arg.into()),
        "/key" => C::UsePrivilegeKey(arg.into()),
        "/server" => C::Message(Chat::Server, arg.into()),
        "/msg" => C::Message(Chat::Private(first.parse()?), rest.into()),
        "/poke" => C::Poke(first.parse()?, rest.into()),
        "/info" => C::Inspect(arg.parse()?),
        "/files" => C::ListFiles(channel),
        "/delete" => C::DeleteFile(channel, arg.parse()?),
        "/upload" | "/download" => {
            ensure!(jobs.len() < 4, "Four transfers already in progress");
            let transfer = s.transfers();
            if cmd == "/upload" {
                let path = PathBuf::from(arg);
                jobs.spawn(async move {
                    let file = transfer.upload(channel, &path, progress).await?;
                    Ok(format!("Uploaded #{} {}", file.id, file.name))
                });
            } else {
                let id = first.parse::<u64>()?;
                let file = s
                    .state
                    .files
                    .get(&channel)
                    .and_then(|list| list.iter().find(|f| f.id == id))
                    .context("Refresh /files")?
                    .clone();
                let path = PathBuf::from(rest);
                jobs.spawn(async move {
                    transfer.download(channel, &file, &path, progress).await?;
                    Ok(format!("Saved {}", path.display()))
                });
            }
            return Ok(false);
        }
        "/kick" => C::Kick {
            session: first.parse()?,
            scope: Scope::Server,
            reason: rest.into(),
        },
        "/ban" => C::Ban(Ban {
            target: BanTarget::User(
                s.state
                    .members
                    .get(&first.parse()?)
                    .context("Member not found")?
                    .uid,
            ),
            reason: rest.into(),
            expires_unix_s: None,
        }),
        "/bans" => C::ListBans,
        "/unban" => C::Unban(arg.parse()?),
        "/move" => C::Move(first.parse()?, rest.parse()?),
        "/talk" => C::GrantTalk(first.parse()?, enabled(rest)?),
        _ if cmd.starts_with('/') => bail!("Unknown command. /help"),
        _ => C::Message(Chat::Channel(channel), line.into()),
    };
    s.command(packet)?;
    Ok(false)
}
fn progress(n: u64, total: u64) {
    if n == total || n % (4 * 1024 * 1024) == 0 {
        println!("{n}/{total} B");
    }
}
fn show(id: u64, p: S) {
    let text = match p {
        S::Message {
            sender, chat, text, ..
        } => format!("{chat:?} <{sender}> {}", clean(&text)),
        S::Poke(sender, text) => format!("Poke #{sender}: {}", clean(&text)),
        S::Info(info) => format!("{info:?}"),
        S::Log(s) => clean(&s),
        S::MemberUpdated(m) => format!("{} {} → channel {}", m.session, m.nick, m.channel),
        S::MemberRemoved(n) => format!("Left #{n}"),
        S::FileEntry(_, f) => format!("#{} {} ({} B)", f.id, f.name, f.size),
        S::BanEntry(n, b) => format!("Ban #{n}: {b:?}"),
        S::Rejected(f) => format!("Rejected: {f:?}"),
        S::Accepted => "OK".into(),
        _ => return,
    };
    println!("[{id}] {text}");
}
async fn run(mut args: Args) -> Result<()> {
    if args.devices {
        devices();
        return Ok(());
    }
    let paths = Paths::discover()?;
    paths.create()?;
    let mut prefs = Preferences::load(&paths.config)?;
    let identity = profile::identity(&paths, args.identity.as_deref())?;
    println!("UID: {}", identity.uid());
    if let Some(path) = args.export_identity {
        identity.export(path)?;
        if args.servers.is_empty() {
            return Ok(());
        }
    }
    if args.servers.is_empty() {
        println!("Bookmarks: {:?}", prefs.servers.keys().collect::<Vec<_>>());
        println!("Server address or @bookmark:");
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        if line.trim().is_empty() {
            return Ok(());
        }
        args.servers.push(line.trim().into());
    }
    ensure!(args.servers.len() <= 16, "Up to 16 connections");
    ensure!(
        args.servers.len() == 1 || (!args.password && args.save.is_none()),
        "Password and save are only for a single server"
    );
    let pin = match args.cert {
        Some(path) => profile::fingerprint(&path)?,
        None => args.pin.unwrap_or_default(),
    };
    let mut servers = Vec::new();
    for address in args.servers {
        let mut server = if let Some(name) = address.strip_prefix('@') {
            prefs.servers.get(name).context("Unknown bookmark")?.clone()
        } else {
            let is_ts = args.ts3 || caber_client::ts3::looks_like_ts_address(&address);
            Bookmark {
                address,
                nick: "User".into(),
                fingerprint: if is_ts { String::new() } else { pin.clone() },
                protocol: if is_ts {
                    caber_client::profile::Protocol::TeamSpeak
                } else {
                    caber_client::profile::Protocol::Caber
                },
            }
        };
        if let Some(nick) = &args.nick {
            server.nick = nick.clone();
        }
        servers.push(server);
    }
    let password = args
        .password
        .then(|| rpassword::prompt_password("Server password: "))
        .transpose()?;
    let options = DeviceOptions {
        host: None,
        input_id: args.input.map(|v| v.parse()).transpose()?,
        output_id: args.output.map(|v| v.parse()).transpose()?,
    };
    let mut running = None;
    let mut media = None;
    if !args.no_audio && servers.iter().any(|b| !b.fingerprint.is_empty()) {
        let (streams, port) = worker::start(&options, Profile::Voice, 64)
            .context("Audio: check --devices or use --no-audio")?;
        running = Some(streams);
        let mut m = Media::new(port);
        m.controls.capture.activation = match args.mode.unwrap_or(Mode::Ptt) {
            Mode::Ptt => Activation::PushToTalk,
            Mode::Vad => Activation::Vad,
            Mode::Continuous => Activation::Continuous,
        };
        m.controls.capture.denoise = !args.no_denoise;
        for (uid, &percent) in &prefs.volume {
            m.volume(
                Uid(*blake3::Hash::from_hex(uid)?.as_bytes()),
                Level {
                    percent,
                    muted: percent == 0,
                },
            )?;
        }
        media = Some(m);
    }
    let mut h = Hub::new(identity, media);
    if args.no_audio {
        h.set_status(Status {
            muted: true,
            deafened: true,
            away: false,
        })?;
    }
    for b in &servers {
        h.add(b.clone(), password.clone());
    }
    let (tx, mut actions) = mpsc::unbounded_channel();
    let (lines, mut input) = mpsc::channel(32);
    let ptt = args.ptt.unwrap_or_else(|| "F8".into());
    let mut started = false;
    let mut jobs = JoinSet::new();
    let mut clock = tokio::time::interval(Duration::from_millis(10));
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut save = args.save;
    let mut last_errors = 0;
    let interrupt = tokio::signal::ctrl_c();
    tokio::pin!(interrupt);
    loop {
        tokio::select! {
            _=&mut interrupt=>break,
            _=clock.tick(),if running.is_some()&&!h.sessions.is_empty()=>{
                if let Some(streams)=&running{
                    let errors=streams.streams.stats.errors.load(std::sync::atomic::Ordering::Relaxed);
                    if errors!=last_errors{eprintln!("Device errors: {errors}");last_errors=errors;}
                    ensure!(streams.is_running(),"DSP stopped");
                }
                h.tick()?;
            }
            result=h.next()=>{
                let (id,update)=result?;
                match update{
                    Update::Connected=>{
                        let s=&h.sessions[&id].state;
                        println!("[{id}] {} / session {} / {} slots\n{}",s.name,s.session,s.slots,clean(&s.message));
                        if let Some(name)=save.take(){prefs.servers.insert(name,servers[0].clone());prefs.save(&paths.config)?;}
                        if !started{
                            started=true;println!("/help — commands. PTT: {ptt}, mic Ctrl+Shift+M, sound Ctrl+Shift+D");
                            if !args.no_desktop {
                                let hk = desktop::Hotkeys {
                                    ptt: ptt.clone(),
                                    ..Default::default()
                                };
                                desktop::start(tx.clone(), hk);
                            }
                            let lines=lines.clone();
                            std::thread::spawn(move ||{
                                for line in std::io::stdin().lock().lines().map_while(Result::ok){
                                    if lines.blocking_send(line).is_err(){return;}
                                }
                                let _=lines.blocking_send("/quit".into());
                            });
                        }
                    }
                    Update::Activity(Event::Packet(p))=>show(id,p),
                    Update::Offline{message,retrying}=>{
                        eprintln!("[{id}] {} {}",clean(&message),if retrying{"Reconnecting…"}else{""});
                        if h.sessions.is_empty()&&!h.pending(){bail!("No connections");}
                    }
                    _=>{}
                }
            }
            Some(line)=input.recv()=>{
                let line:String=line;
                if !line.trim().is_empty(){
                    match command(line.trim(),&mut h,&mut jobs,&mut prefs,&paths.config){Ok(true)=>break,Err(e)=>eprintln!("{e:#}"),_=>{}}
                }
                if h.sessions.is_empty()&&!h.pending(){break;}
            }
            Some(a)=actions.recv()=>match action(&mut h,a){Ok(true)=>break,Err(e)=>eprintln!("{e:#}"),_=>{}},
            Some(result)=jobs.join_next(),if !jobs.is_empty()=>match result?{Ok(msg)=>println!("{msg}"),Err(e)=>eprintln!("File: {e:#}")}
        }
    }
    jobs.shutdown().await;
    h.shutdown().await;
    Ok(())
}
