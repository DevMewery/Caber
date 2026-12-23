use super::*;
use caber_audio::worker::RunningAudio;
use std::collections::BTreeSet;
use tokio::sync::watch;

pub(super) enum Cmd {
    Connect(Bookmark, Option<String>),
    Close(u64),
    Select(u64),
    Packet(u64, u64, C),
    Whisper(u64, u64, Vec<WhisperTarget>),
    Level(Uid, u16),
    Configure(Option<Settings>),
    Action(Action),
    Away,
    Identity(Identity),
    Hidden(bool),
}
pub(super) enum Notice {
    Online(u64),
    Offline(u64, String, bool, Option<String>),
    Log(u64, String),
    Info(u64, ConnectionInfo),
    Error(String),
    Tray,
    Restore,
    Selected(u64),
    Quit,
}
pub(super) struct View {
    pub generation: u64,
    pub state: State,
    pub transfers: Transfers,
}
#[derive(Default, Clone)]
pub(super) struct Live {
    pub views: BTreeMap<u64, Arc<View>>,
    pub active: Option<u64>,
    pub status: Status,
    pub metrics: Option<(f32, u64, u64)>,
    pub stats: BTreeMap<u64, caber_client::session::NetStats>,
    pub speaking: BTreeSet<(u64, u32)>,
    pub ptt: bool,
    pub whisper: bool,
}
pub(super) struct Bridge {
    pub tx: mpsc::UnboundedSender<Cmd>,
    pub rx: mpsc::UnboundedReceiver<Notice>,
    pub live: watch::Receiver<Live>,
    pub hotkeys: desktop::Handle,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Drop for Bridge {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Action(Action::Quit));
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
impl Bridge {
    pub fn new(
        ctx: egui::Context,
        id: Identity,
        desktop: Option<desktop::Hotkeys>,
        volume: BTreeMap<String, u16>,
    ) -> Self {
        let (tx, commands) = mpsc::unbounded_channel();
        let (events, rx) = mpsc::unbounded_channel();
        let (publish, live) = watch::channel(Live::default());
        let (keys, actions) = mpsc::unbounded_channel();
        let hotkeys = match desktop {
            Some(hk) => desktop::start(keys, hk),
            None => desktop::Handle::disabled(),
        };
        let rt = tokio::runtime::Handle::current();
        let thread = std::thread::spawn(move || {
            rt.block_on(network(ctx, id, volume, commands, actions, events, publish))
        });
        Self {
            tx,
            rx,
            live,
            hotkeys,
            thread: Some(thread),
        }
    }
}

// Keep CPAL streams on their opening thread, independent of the window event loop.
async fn network(
    ctx: egui::Context,
    id: Identity,
    volume: BTreeMap<String, u16>,
    mut commands: mpsc::UnboundedReceiver<Cmd>,
    mut actions: mpsc::UnboundedReceiver<Action>,
    events: mpsc::UnboundedSender<Notice>,
    publish: watch::Sender<Live>,
) {
    let mut h = Hub::new(id, None);
    let mut audio = None;
    let mut levels = volume;
    let mut state = Live::default();
    let mut dirty = BTreeSet::new();
    let mut hidden = false;
    let mut deferred = VecDeque::new();
    let mut last = Instant::now();
    let mut clock = tokio::time::interval(Duration::from_millis(10));
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut refresh = tokio::time::interval(Duration::from_millis(100));
    refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut stats = tokio::time::interval(Duration::from_secs(2));
    stats.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let mut wake = false;
        let mut sample_stats = false;
        let mut notify = |n| {
            if hidden && matches!(n, Notice::Log(..) | Notice::Info(..) | Notice::Error(_)) {
                if deferred.len() >= 64 {
                    deferred.pop_front();
                }
                deferred.push_back(n);
                return;
            }
            wake = true;
            let _ = events.send(n);
        };
        let command = tokio::select! {
            Some(c)=commands.recv()=>Some(c),
            Some(a)=actions.recv()=>Some(Cmd::Action(a)),
            _=stats.tick(),if !hidden && !h.sessions.is_empty()=>{
                sample_stats = true;
                None
            },
            _=clock.tick(),if audio.is_some() && h.active.is_some()=>{
                if let Err(e)=h.tick(){notify(Notice::Error(e.to_string()));h.media=None;audio=None;}
                None
            }
            _=refresh.tick(),if !dirty.is_empty() || !state.speaking.is_empty() || audio.is_some()=>{
                if audio.as_ref().is_some_and(|r:&RunningAudio|!r.is_running()){
                    notify(Notice::Error("DSP stopped".into()));h.media=None;audio=None;
                }
                None
            }
            result=h.next()=>{
                match result{
                    Ok((id,Update::Connected))=>{dirty.insert(id);notify(Notice::Online(id));}
                    Ok((id,Update::Offline{message,retrying}))=>{
                        state.views.remove(&id);
                        notify(Notice::Offline(id,message,retrying,h.untrusted.remove(&id)));
                    }
                    Ok((id,Update::Activity(Event::Packet(p))))=>{
                        dirty.insert(id);
                        match p {
                            S::Poke(who,text)=>notify(Notice::Log(id,format!("Poked by #{who}: {text}"))),
                            S::Info(i)=>notify(Notice::Info(id,i)),
                            S::Rejected(f)=>notify(Notice::Log(id,format!("Server rejected: {f:?}"))),
                            S::Log(s)=>notify(Notice::Log(id,s)),
                            _=>{}
                        }
                    }
                    Ok(_)=>{},
                    Err(e)=>notify(Notice::Error(e.to_string())),
                }
                None
            }
        };
        let immediate = command.is_some();
        match command {
            Some(Cmd::Action(Action::Quit)) => {
                notify(Notice::Quit);
                ctx.request_repaint();
                break;
            }
            Some(Cmd::Action(Action::TrayReady)) => notify(Notice::Tray),
            Some(Cmd::Action(Action::Restore)) => {
                notify(Notice::Restore);
                hidden = false;
                for n in deferred.drain(..) {
                    let _ = events.send(n);
                }
            }
            Some(Cmd::Action(Action::Next)) => {
                if let Err(e) = action(&mut h, Action::Next) {
                    notify(Notice::Error(e.to_string()));
                } else if let Some(id) = h.active {
                    notify(Notice::Selected(id));
                }
            }
            Some(Cmd::Hidden(v)) => hidden = v,
            Some(c) => {
                if let Err(e) = apply(c, &mut h, &mut audio, &mut levels) {
                    notify(Notice::Error(format!("{e:#}")));
                }
            }
            None => {}
        }
        if !immediate && !wake && !sample_stats && last.elapsed() < Duration::from_millis(95) {
            continue;
        }
        last = Instant::now();
        state.views.retain(|id, _| h.sessions.contains_key(id));
        let changed = !dirty.is_empty();
        for id in std::mem::take(&mut dirty) {
            if let Some(s) = h.sessions.get(&id) {
                state.views.insert(
                    id,
                    Arc::new(View {
                        generation: s.id,
                        state: s.state.clone(),
                        transfers: s.transfers(),
                    }),
                );
            }
        }
        state.active = h.active;
        state.status = h.status;
        let metrics = h.media.as_ref().map(Media::metrics);
        let metrics_changed = state.metrics != metrics;
        state.metrics = metrics;
        state.ptt = h.media.as_ref().is_some_and(|m| m.controls.ptt);
        state.whisper = h.media.as_ref().is_some_and(|m| m.whisper.is_some());
        let mut speaking = BTreeSet::new();
        if let (Some(id), Some(m)) = (h.active, &h.media) {
            if m.last_sent
                .is_some_and(|t| t.elapsed() < Duration::from_millis(250))
            {
                if let Some(s) = h.sessions.get(&id) {
                    speaking.insert((id, s.state.session));
                }
            }
        }
        state.stats.retain(|id, _| h.sessions.contains_key(id));
        for (&id, s) in &h.sessions {
            if sample_stats || immediate || !state.stats.contains_key(&id) {
                state.stats.insert(id, s.stats());
            }
            for (&who, t) in &s.state.speakers {
                if t.elapsed() < Duration::from_millis(250) {
                    speaking.insert((id, who));
                }
            }
        }
        wake |= speaking != state.speaking || changed || immediate;
        state.speaking = speaking;
        if wake || metrics_changed || sample_stats {
            publish.send_replace(state.clone());
        }
        if wake && !hidden {
            ctx.request_repaint();
        }
    }
    h.shutdown().await;
    drop(audio);
}

fn apply(
    c: Cmd,
    h: &mut Hub,
    running: &mut Option<RunningAudio>,
    levels: &mut BTreeMap<String, u16>,
) -> Result<()> {
    match c {
        Cmd::Connect(server, password) => {
            h.add(server, password);
        }
        Cmd::Select(id) => {
            if h.active != Some(id) {
                h.focus(id)?;
            }
        }
        Cmd::Close(id) => h.remove(id)?,
        Cmd::Packet(id, g, p) => h
            .sessions
            .get_mut(&id)
            .filter(|s| s.id == g)
            .context("Session closed")?
            .command(p)?,
        Cmd::Whisper(id, g, targets) => {
            ensure!(
                h.active == Some(id) && h.current()?.id == g,
                "Active server changed"
            );
            let enabled = !targets.is_empty();
            audio(h)?.release()?;
            if let Err(e) = h.current()?.command(C::WhisperList { id: 1, targets }) {
                h.set_status(Status {
                    muted: true,
                    ..h.status
                })?;
                return Err(e);
            }
            audio(h)?.whisper = enabled.then_some(1);
        }
        Cmd::Level(uid, percent) => {
            levels.insert(uid.to_string(), percent);
            if let Some(m) = &mut h.media {
                m.volume(
                    uid,
                    Level {
                        percent,
                        muted: percent == 0,
                    },
                )?;
            }
        }
        Cmd::Configure(settings) => {
            let route = h.media.as_ref().and_then(|m| m.whisper);
            h.media = None;
            *running = None;
            if let Some(config) = settings {
                let (streams, mut m) = config.start()?;
                for (key, &percent) in levels.iter() {
                    m.volume(
                        Uid(*blake3::Hash::from_hex(key)?.as_bytes()),
                        Level {
                            percent,
                            muted: percent == 0,
                        },
                    )?;
                }
                m.whisper = route;
                m.controls.capture.muted = h.status.muted || h.status.away;
                m.controls.deafen = h.status.deafened;
                m.release()?;
                *running = Some(streams);
                h.media = Some(m);
            }
        }
        Cmd::Action(a) => {
            action(h, a)?;
        }
        Cmd::Away => h.set_status(Status {
            away: !h.status.away,
            ..h.status
        })?,
        Cmd::Identity(id) => h.set_identity(id)?,
        Cmd::Hidden(_) => {}
    }
    Ok(())
}
