use caber_audio::{
    device::DeviceOptions,
    dsp::Activation,
    worker::{self, RunningAudio},
};
use caber_client::{
    hub::{Hub, Update},
    i18n::I18n,
    media::Media,
    mods::{ModAction, ModContext, ModManager, ThemePalette},
    profile::{self, Bookmark, Preferences, Protocol},
    session::{Event, NetStats, State},
    ts3,
};
use caber_proto::{
    identity::{Identity, Uid},
    packets::{Chat, ClientPacket as C, Profile, ServerPacket as S, Status},
    paths::Paths,
};
use eframe::egui::{self, Color32 as Color, RichText as Text};
use egui_phosphor::regular as icon;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tokio::sync::{mpsc, watch};

#[cfg(target_os = "android")]
mod platform;

fn rgb(c: [u8; 3]) -> Color {
    Color::from_rgb(c[0], c[1], c[2])
}

fn apply_mobile_theme(ctx: &egui::Context, p: &ThemePalette) {
    let mut fonts = egui::FontDefinitions::default();
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    ctx.set_fonts(fonts);
    ctx.set_theme(egui::Theme::Dark);
    let mut v = egui::Visuals::dark();
    v.panel_fill = rgb(p.panel);
    v.window_fill = rgb(p.panel);
    v.extreme_bg_color = rgb(p.bg);
    v.faint_bg_color = rgb(p.faint_bg);
    v.selection.bg_fill = rgb(p.selection);
    v.selection.stroke = egui::Stroke::new(1_f32, Color::WHITE);
    v.hyperlink_color = rgb(p.mint);
    v.widgets.noninteractive.bg_stroke.color = rgb(p.border);
    v.widgets.noninteractive.fg_stroke.color = rgb(p.ink);
    v.widgets.inactive.fg_stroke.color = rgb(p.ink);
    v.widgets.inactive.weak_bg_fill = rgb(p.btn_inactive);
    v.widgets.hovered.weak_bg_fill = rgb(p.btn_hovered);
    v.widgets.active.weak_bg_fill = rgb(p.btn_active);
    ctx.set_visuals(v);
    ctx.style_mut(|s| {
        s.spacing.item_spacing = egui::vec2(10., 8.);
        s.spacing.button_padding = egui::vec2(14., 10.);
        s.spacing.interact_size = egui::vec2(44., 42.);
        s.text_styles
            .insert(egui::TextStyle::Body, egui::FontId::proportional(16.));
        s.text_styles
            .insert(egui::TextStyle::Button, egui::FontId::proportional(16.));
        s.text_styles
            .insert(egui::TextStyle::Heading, egui::FontId::proportional(20.));
    });
}

enum Cmd {
    Lifecycle(i32),
    Connect(Bookmark, Option<String>),
    Disconnect,
    Packet(C),
    SetAudio {
        mode: Activation,
        denoise: bool,
        threshold: f32,
    },
    Ptt(bool),
    ToggleMute,
    ToggleDeafen,
    ToggleAway,
    Quit,
}

#[derive(Clone, Default)]
struct Snapshot {
    state: Option<Arc<State>>,
    stats: Option<NetStats>,
    status: Status,
    speaking: BTreeSet<u32>,
    ptt: bool,
    audio_ready: bool,
    microphone: bool,
    audio_error: String,
    banner: String,
    pin_prompt: Option<String>,
    logs: VecDeque<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Connect,
    Channels,
    Chat,
    Settings,
}

pub struct MobileApp {
    tx: mpsc::UnboundedSender<Cmd>,
    live: watch::Receiver<Snapshot>,
    _thread: Option<std::thread::JoinHandle<()>>,
    dir: PathBuf,
    uid: Uid,
    prefs: Preferences,
    i18n: I18n,
    mods: ModManager,
    palette: ThemePalette,
    page: Page,
    address: String,
    nick: String,
    password: String,
    fingerprint: String,
    bookmark_name: String,
    protocol: Protocol,
    chat_draft: String,
    voice_mode: Activation,
    denoise: bool,
    threshold: f32,
    ptt_held: bool,
    error: String,
}

impl Drop for MobileApp {
    fn drop(&mut self) {
        #[cfg(target_os = "android")]
        platform::unregister();
        let _ = self.tx.send(Cmd::Quit);
        if let Some(t) = self._thread.take() {
            let _ = t.join();
        }
    }
}

impl MobileApp {
    pub fn new(ctx: egui::Context) -> Self {
        let paths = Paths::discover().unwrap_or_else(|_| Paths {
            config: PathBuf::from("/tmp/caber/config"),
            data: PathBuf::from("/tmp/caber/data"),
        });
        let _ = paths.create();
        let prefs = Preferences::load(&paths.config).unwrap_or_default();
        let identity = profile::identity(&paths, None).unwrap_or_else(|_| Identity::generate());
        let uid = identity.uid();
        let mods = ModManager::load(&paths.config, &prefs.disabled_mods);
        let palette = mods.active_theme();
        let mut i18n = I18n::new(if prefs.language.is_empty() {
            "en"
        } else {
            &prefs.language
        });
        i18n.load_dir(&paths.config.join("locales"));
        for loc in mods.locales() {
            i18n.register(loc.code.clone(), loc.name.clone(), loc.strings.clone());
        }
        apply_mobile_theme(&ctx, &palette);

        let (tx, rx) = mpsc::unbounded_channel();
        #[cfg(target_os = "android")]
        platform::register(ctx.clone(), tx.clone());
        #[cfg(not(target_os = "android"))]
        let _ = tx.send(Cmd::Lifecycle(2));
        let (pub_tx, live) = watch::channel(Snapshot::default());
        let bg_ctx = ctx.clone();
        let thread = std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
            else {
                return;
            };
            rt.block_on(backend_loop(bg_ctx, identity, rx, pub_tx));
        });

        Self {
            tx,
            live,
            _thread: Some(thread),
            dir: paths.config,
            uid,
            prefs,
            i18n,
            mods,
            palette,
            page: Page::Connect,
            address: String::new(),
            nick: "User".into(),
            password: String::new(),
            fingerprint: String::new(),
            bookmark_name: String::new(),
            protocol: Protocol::Caber,
            chat_draft: String::new(),
            voice_mode: Activation::PushToTalk,
            denoise: true,
            threshold: -42.0,
            ptt_held: false,
            error: String::new(),
        }
    }

    fn save_prefs(&mut self) {
        if let Err(e) = self.prefs.save(&self.dir) {
            self.error = e.to_string();
        }
    }

    fn reload_mods(&mut self, ctx: &egui::Context) {
        self.mods = ModManager::load(&self.dir, &self.prefs.disabled_mods);
        self.palette = self.mods.active_theme();
        let lang = if self.prefs.language.is_empty() {
            "en".to_owned()
        } else {
            self.prefs.language.clone()
        };
        let mut i18n = I18n::new(&lang);
        i18n.load_dir(&self.dir.join("locales"));
        for loc in self.mods.locales() {
            i18n.register(loc.code.clone(), loc.name.clone(), loc.strings.clone());
        }
        i18n.set_language(&lang);
        self.i18n = i18n;
        apply_mobile_theme(ctx, &self.palette);
    }

    fn start_connect(&mut self) {
        let addr = self.address.trim().to_owned();
        let nick = self.nick.trim().to_owned();
        if addr.is_empty() || nick.is_empty() {
            self.error = "Enter server address and nickname".into();
            return;
        }
        let protocol = if ts3::looks_like_ts_address(&addr) {
            Protocol::TeamSpeak
        } else {
            self.protocol
        };
        let bookmark = Bookmark {
            address: addr,
            nick,
            fingerprint: self.fingerprint.trim().to_owned(),
            protocol,
        };
        if !self.bookmark_name.trim().is_empty() {
            self.prefs
                .servers
                .insert(self.bookmark_name.trim().to_owned(), bookmark.clone());
            self.save_prefs();
        }
        let pwd = (!self.password.is_empty()).then(|| self.password.clone());
        let _ = self.tx.send(Cmd::Connect(bookmark, pwd));
        self.page = Page::Channels;
    }
}

async fn backend_loop(
    ctx: egui::Context,
    identity: Identity,
    mut rx: mpsc::UnboundedReceiver<Cmd>,
    pub_tx: watch::Sender<Snapshot>,
) {
    let mut hub = Hub::new(identity, None);
    let mut running_audio: Option<RunningAudio> = None;
    let mut active_id: Option<u64> = None;
    let mut snap = Snapshot::default();
    let mut clock = tokio::time::interval(Duration::from_millis(15));
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut lifecycle = 0;
    let mut settings = (Activation::PushToTalk, true, -42.0);
    let mut opened = 0;

    let push_log = |snap: &mut Snapshot, msg: String| {
        if snap.logs.len() >= 100 {
            snap.logs.pop_front();
        }
        snap.logs.push_back(msg);
    };

    loop {
        let mut changed = false;
        tokio::select! {
            Some(cmd) = rx.recv() => {
                changed = true;
                match cmd {
                    Cmd::Quit => break,
                    Cmd::Lifecycle(state)=>lifecycle=state,
                    Cmd::Connect(b, pwd) => {
                        snap.state=None;
                        snap.stats=None;
                        if let Some(old) = active_id.take() {
                            let _ = hub.remove(old);
                        }
                        snap.pin_prompt = None;
                        snap.banner = format!("Connecting to {}…", b.address);
                        active_id = Some(hub.add(b, pwd));
                    }
                    Cmd::Disconnect => {
                        if let Some(old) = active_id.take() {
                            let _ = hub.remove(old);
                        }
                        snap.state = None;
                        snap.stats = None;
                        snap.banner = "Disconnected".into();
                    }
                    Cmd::Packet(p) => {
                        if let Ok(s) = hub.current() {
                            if let Err(e) = s.command(p) {
                                push_log(&mut snap, format!("Error: {e:#}"));
                            }
                        }
                    }
                    Cmd::SetAudio { mode, denoise, threshold } => {
                        settings=(mode,denoise,threshold);
                        opened = -1;
                    }
                    Cmd::Ptt(down) => {
                        let down=down && snap.microphone;
                        if let Some(m) = &mut hub.media {
                            m.controls.ptt = down;
                            let _ = hub.tick();
                        }
                        snap.ptt = down;
                    }
                    Cmd::ToggleMute => {
                        let mut st = hub.status;
                        st.muted = !st.muted;
                        let _ = hub.set_status(st);
                    }
                    Cmd::ToggleDeafen => {
                        let mut st = hub.status;
                        st.deafened = !st.deafened;
                        let _ = hub.set_status(st);
                    }
                    Cmd::ToggleAway => {
                        let mut st = hub.status;
                        st.away = !st.away;
                        let _ = hub.set_status(st);
                    }
                }
            }
            _ = clock.tick(), if running_audio.is_some() && hub.active.is_some() => {
                let _ = hub.tick();
                if let Some(session) = hub.active.and_then(|id| hub.sessions.get(&id)) {
                    changed = snap.speaking.iter().any(|id| {
                        session.state.speakers.get(id).is_none_or(|t| t.elapsed() >= Duration::from_millis(250))
                    });
                }
            }
            res = hub.next() => {
                changed = true;
                match res {
                    Ok((id, Update::Connected)) => {
                        let _ = hub.select(id);
                        snap.banner = "Connected".into();
                        snap.pin_prompt = None;
                    }
                    Ok((id, Update::Offline { message, retrying })) => {
                        snap.state = None;
                        snap.stats = None;
                        snap.pin_prompt = hub.untrusted.remove(&id);
                        snap.banner = if retrying {
                            format!("{message} · Reconnecting…")
                        } else {
                            message
                        };
                    }
                    Ok((_, Update::Activity(Event::Voice(header, _, _)))) => {
                        // Hub has already queued the Opus frame. Only redraw when
                        // the speaker indicator changes, not for each 20 ms packet.
                        changed = lifecycle != 0 && !snap.speaking.contains(&header.sender);
                    }
                    Ok((_, Update::Activity(Event::Packet(p)))) => {
                        match p {
                            S::Log(s) => push_log(&mut snap, s),
                            S::Poke(who, text) => push_log(&mut snap, format!("Poke #{who}: {text}")),
                            S::Rejected(f) => push_log(&mut snap, format!("Rejected: {f:?}")),
                            _ => {}
                        }
                    }
                    Ok(_) => {}
                    Err(e) => push_log(&mut snap, format!("Error: {e:#}")),
                }
            }
        }
        if changed {
            let desired = if hub.active.is_some() { lifecycle } else { 0 };
            if opened != desired {
                opened = desired;
                hub.media = None;
                running_audio = None;
                snap.ptt = false;
                snap.audio_ready = false;
                snap.microphone = false;
                snap.audio_error.clear();
                if desired > 0 {
                    let (mode, denoise, threshold) = settings;
                    let mut capture = desired == 2;
                    let mut result = start_audio(mode, denoise, threshold, capture);
                    if let Err(e) = &result {
                        if capture {
                            snap.audio_error = format!("Microphone: {e:#}");
                            capture = false;
                            result = start_audio(mode, denoise, threshold, false);
                        }
                    }
                    match result {
                        Ok((r, mut m)) => {
                            m.controls.capture.muted =
                                !capture || hub.status.muted || hub.status.away;
                            m.controls.deafen = hub.status.deafened;
                            running_audio = Some(r);
                            hub.media = Some(m);
                            snap.audio_ready = true;
                            snap.microphone = capture;
                        }
                        Err(e) => snap.audio_error = format!("Audio: {e:#}"),
                    }
                }
            }
            snap.status = hub.status;
            if let Some(s) = active_id.and_then(|id| hub.sessions.get(&id)) {
                snap.state = Some(Arc::new(s.state.clone()));
                snap.stats = Some(s.stats());
                snap.speaking = s
                    .state
                    .speakers
                    .iter()
                    .filter(|(_, t)| t.elapsed() < Duration::from_millis(250))
                    .map(|(&id, _)| id)
                    .collect();
            }
            pub_tx.send_replace(snap.clone());
            ctx.request_repaint();
        }
    }
    hub.shutdown().await;
    drop(running_audio);
}

fn start_audio(
    mode: Activation,
    denoise: bool,
    threshold: f32,
    capture: bool,
) -> anyhow::Result<(RunningAudio, Media)> {
    let start = if capture {
        worker::start
    } else {
        worker::start_playback
    };
    let (running, port) = start(&DeviceOptions::default(), Profile::Voice, 64)?;
    let mut media = Media::new(port);
    media.controls.capture.activation = mode;
    media.controls.capture.denoise = denoise;
    let hyst = media.controls.capture.open_dbfs - media.controls.capture.close_dbfs;
    media.controls.capture.open_dbfs = threshold;
    media.controls.capture.close_dbfs = threshold - hyst;
    Ok((running, media))
}

fn field(ui: &mut egui::Ui, id: i32, value: &mut String, hint: &str, error: &mut String) -> bool {
    let width = if id == 5 {
        (ui.available_width() - 80.).max(60.)
    } else {
        ui.available_width()
    };
    #[cfg(target_os = "android")]
    {
        let label = if value.is_empty() {
            hint
        } else if id == 2 {
            "••••••"
        } else {
            value.as_str()
        };
        if ui
            .add_sized([width, 38.], egui::Button::new(label).truncate())
            .clicked()
        {
            if let Err(e) = platform::invoke(Some((id, value))) {
                *error = e.to_string();
            }
        }
        false
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = error;
        ui.add(
            egui::TextEdit::singleline(value)
                .password(id == 2)
                .hint_text(hint)
                .desired_width(width),
        )
        .changed()
    }
}

impl eframe::App for MobileApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let snap = self.live.borrow().clone();
        #[cfg(not(target_os = "android"))]
        let send_chat = false;
        #[cfg(target_os = "android")]
        let send_chat = if let Some((id, text, send)) = platform::drain() {
            match id {
                0 => {
                    if ts3::looks_like_ts_address(&text) {
                        self.protocol = Protocol::TeamSpeak;
                    }
                    self.address = text;
                }
                1 => self.nick = text,
                2 => self.password = text,
                3 => self.fingerprint = text,
                4 => self.bookmark_name = text,
                5 => self.chat_draft = text,
                _ => {}
            }
            id == 5 && send
        } else {
            false
        };
        let accent = rgb(self.palette.accent);
        let mint = rgb(self.palette.mint);
        let green = rgb(self.palette.green);
        let red = rgb(self.palette.red);
        let dim = rgb(self.palette.dim);
        let primary_fill = rgb(self.palette.primary);

        egui::TopBottomPanel::top("mobile_top").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    Text::new(format!("{}  Caber", icon::WAVEFORM))
                        .strong()
                        .color(accent)
                        .size(20.),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Some(st) = &snap.stats {
                        ui.colored_label(
                            green,
                            format!("{} {} ms", icon::RECORD, st.rtt.as_millis()),
                        );
                    } else {
                        ui.colored_label(dim, self.i18n.t("Disconnected"));
                    }
                });
            });
        });

        egui::TopBottomPanel::bottom("mobile_nav").show(ctx, |ui| {
            ui.columns(4, |cols| {
                let items = [
                    (Page::Connect, icon::PLUG, self.i18n.t("Connect")),
                    (Page::Channels, icon::SPEAKER_HIGH, "Channels"),
                    (Page::Chat, icon::CHAT_CIRCLE, "Chat"),
                    (Page::Settings, icon::GEAR, self.i18n.t("Settings")),
                ];
                for (i, (page, glyph, label)) in items.into_iter().enumerate() {
                    let selected = self.page == page;
                    if cols[i]
                        .selectable_label(selected, format!("{glyph}\n{label}"))
                        .clicked()
                    {
                        self.page = page;
                    }
                }
            });
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            if self.ptt_held
                && (self.page != Page::Channels
                    || !snap.microphone
                    || !ctx.input(|i| i.pointer.primary_down()))
            {
                self.ptt_held = false;
                let _ = self.tx.send(Cmd::Ptt(false));
            }
            if !snap.audio_error.is_empty() {
                ui.colored_label(red, &snap.audio_error);
            }
            #[cfg(target_os = "android")]
            if snap.state.is_some() && !snap.microphone {
                if snap.audio_ready {
                    ui.label("Listen only");
                }
                if ui.button("Enable microphone").clicked() {
                    if let Err(e) = platform::invoke(None) {
                        self.error = e.to_string();
                    }
                    let _ = self.tx.send(Cmd::SetAudio {
                        mode: self.voice_mode,
                        denoise: self.denoise,
                        threshold: self.threshold,
                    });
                }
            }
            if !self.error.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(red, &self.error);
                    if ui.small_button("×").clicked() {
                        self.error.clear();
                    }
                });
                ui.separator();
            }
            egui::ScrollArea::vertical()
                .id_salt(self.page as u8)
                .stick_to_bottom(self.page == Page::Chat)
                .show(ui, |ui| match self.page {
                    Page::Connect => {
                        ui.heading(self.i18n.t("Connect to Server"));
                        ui.horizontal(|ui| {
                            ui.selectable_value(
                                &mut self.protocol,
                                Protocol::Caber,
                                "Caber (QUIC)",
                            );
                            ui.selectable_value(
                                &mut self.protocol,
                                Protocol::TeamSpeak,
                                "TeamSpeak 3",
                            );
                        });
                        ui.label(self.i18n.t("Server address"));
                        if field(
                            ui,
                            0,
                            &mut self.address,
                            "voice.example.org:9987",
                            &mut self.error,
                        ) && ts3::looks_like_ts_address(&self.address)
                        {
                            self.protocol = Protocol::TeamSpeak;
                        }
                        ui.label(self.i18n.t("Nickname"));
                        field(ui, 1, &mut self.nick, "Nickname", &mut self.error);
                        ui.label(self.i18n.t("Server password (optional)"));
                        field(ui, 2, &mut self.password, "Optional", &mut self.error);
                        if self.protocol == Protocol::Caber {
                            ui.label(self.i18n.t("Certificate fingerprint · BLAKE3"));
                            field(ui, 3, &mut self.fingerprint, "Optional", &mut self.error);
                        }
                        ui.label(self.i18n.t("Bookmark name"));
                        field(ui, 4, &mut self.bookmark_name, "Optional", &mut self.error);
                        ui.add_space(6.);
                        if ui
                            .add_sized(
                                [ui.available_width(), 44.],
                                egui::Button::new(
                                    Text::new(self.i18n.t("Connect"))
                                        .strong()
                                        .color(Color::WHITE),
                                )
                                .fill(primary_fill),
                            )
                            .clicked()
                        {
                            self.start_connect();
                        }
                        if snap.state.is_some()
                            && ui
                                .add_sized(
                                    [ui.available_width(), 40.],
                                    egui::Button::new(self.i18n.t("Disconnect")),
                                )
                                .clicked()
                        {
                            let _ = self.tx.send(Cmd::Disconnect);
                        }
                        if !self.prefs.servers.is_empty() {
                            ui.separator();
                            ui.heading(self.i18n.t("Bookmarks"));
                            for (name, bm) in self.prefs.servers.clone() {
                                if ui
                                    .button(format!(
                                        "{}  {} ({})",
                                        icon::BOOKMARK,
                                        name,
                                        bm.address
                                    ))
                                    .clicked()
                                {
                                    self.address = bm.address;
                                    self.nick = bm.nick;
                                    self.fingerprint = bm.fingerprint;
                                    self.protocol = bm.protocol;
                                    self.bookmark_name = name;
                                }
                            }
                        }
                    }
                    Page::Channels => {
                        if let Some(pin) = &snap.pin_prompt {
                            ui.colored_label(mint, "Verify server BLAKE3 fingerprint:");
                            ui.monospace(pin);
                            if ui.button("Trust & Connect").clicked() {
                                self.fingerprint = pin.clone();
                                self.start_connect();
                            }
                            ui.separator();
                        }
                        if let Some(state) = &snap.state {
                            ui.heading(&state.name);
                            ui.horizontal(|ui| {
                                if ui
                                    .button(
                                        Text::new(if snap.status.muted {
                                            format!("{} Muted", icon::MICROPHONE_SLASH)
                                        } else {
                                            format!("{} Mic", icon::MICROPHONE)
                                        })
                                        .color(if snap.status.muted { red } else { Color::WHITE }),
                                    )
                                    .clicked()
                                {
                                    let _ = self.tx.send(Cmd::ToggleMute);
                                }
                                if ui
                                    .button(
                                        Text::new(if snap.status.deafened {
                                            format!("{} Deaf", icon::SPEAKER_SLASH)
                                        } else {
                                            format!("{} Sound", icon::HEADPHONES)
                                        })
                                        .color(
                                            if snap.status.deafened {
                                                red
                                            } else {
                                                Color::WHITE
                                            },
                                        ),
                                    )
                                    .clicked()
                                {
                                    let _ = self.tx.send(Cmd::ToggleDeafen);
                                }
                                if ui
                                    .button(
                                        Text::new(format!("{} Away", icon::MOON)).color(
                                            if snap.status.away { red } else { Color::WHITE },
                                        ),
                                    )
                                    .clicked()
                                {
                                    let _ = self.tx.send(Cmd::ToggleAway);
                                }
                            });
                            if snap.microphone && self.voice_mode == Activation::PushToTalk {
                                let ptt_btn =
                                    ui.add_sized(
                                        [ui.available_width(), 52.],
                                        egui::Button::new(
                                            Text::new(if snap.ptt {
                                                "Speaking…"
                                            } else {
                                                self.i18n.t("Hold PTT")
                                            })
                                            .strong()
                                            .color(Color::WHITE),
                                        )
                                        .fill(if snap.ptt { green } else { primary_fill }),
                                    );
                                let down = ptt_btn.is_pointer_button_down_on();
                                if down != self.ptt_held {
                                    self.ptt_held = down;
                                    let _ = self.tx.send(Cmd::Ptt(down));
                                }
                            }
                            ui.separator();
                            let mut by_channel: BTreeMap<u32, Vec<_>> = BTreeMap::new();
                            for m in state.members.values() {
                                by_channel.entry(m.channel).or_default().push(m);
                            }
                            let mut chans: Vec<_> = state.channels.values().collect();
                            chans.sort_by_key(|c| (c.parent.unwrap_or(0), c.order, c.id));
                            for ch in chans {
                                let inside = state.me().is_some_and(|m| m.channel == ch.id);
                                let color = if inside { mint } else { rgb(self.palette.ink) };
                                if ui
                                    .button(
                                        Text::new(format!("{}  {}", icon::SPEAKER_HIGH, ch.name))
                                            .color(color),
                                    )
                                    .clicked()
                                {
                                    let _ = self.tx.send(Cmd::Packet(C::Join {
                                        channel: ch.id,
                                        password: None,
                                    }));
                                }
                                if let Some(members) = by_channel.get(&ch.id) {
                                    for m in members {
                                        let talking = snap.speaking.contains(&m.session);
                                        ui.horizontal(|ui| {
                                            ui.add_space(20.);
                                            ui.colored_label(
                                                if talking { green } else { dim },
                                                format!("{}  {}", icon::USER, m.nick),
                                            );
                                        });
                                    }
                                }
                            }
                        } else {
                            ui.label(&snap.banner);
                        }
                    }
                    Page::Chat => {
                        if let Some(state) = &snap.state {
                            for (sender, _chat, text, _) in &state.history {
                                let who = state
                                    .members
                                    .get(sender)
                                    .map_or("Server", |m| m.nick.as_str());
                                ui.horizontal_wrapped(|ui| {
                                    ui.colored_label(mint, format!("{who}:"));
                                    ui.label(text);
                                });
                            }
                            ui.separator();
                            ui.horizontal(|ui| {
                                field(
                                    ui,
                                    5,
                                    &mut self.chat_draft,
                                    self.i18n.t("Type a message..."),
                                    &mut self.error,
                                );
                                if (ui.button("Send").clicked() || send_chat)
                                    && !self.chat_draft.trim().is_empty()
                                    && state.me().is_some()
                                {
                                    let raw = std::mem::take(&mut self.chat_draft);
                                    let room_id = state.me().unwrap().channel;
                                    let mod_ctx = ModContext {
                                        nick: state.me().map_or("", |m| m.nick.as_str()),
                                        channel: state.room().map_or("", |r| r.name.as_str()),
                                        server: &state.name,
                                        args: "",
                                    };
                                    if let Some(act) = self.mods.run_command(&raw, &mod_ctx) {
                                        match act {
                                            ModAction::Chat(m) => {
                                                let _ = self.tx.send(Cmd::Packet(C::Message(
                                                    Chat::Channel(room_id),
                                                    m,
                                                )));
                                            }
                                            ModAction::Rename(n) => {
                                                let _ = self.tx.send(Cmd::Packet(C::Rename(n)));
                                            }
                                            ModAction::Log(_) => {}
                                        }
                                    } else {
                                        let _ = self.tx.send(Cmd::Packet(C::Message(
                                            Chat::Channel(room_id),
                                            raw,
                                        )));
                                    }
                                }
                            });
                        } else {
                            for line in &snap.logs {
                                ui.label(line);
                            }
                        }
                    }
                    Page::Settings => {
                        ui.heading(self.i18n.t("Language"));
                        let langs = self.i18n.available();
                        let cur = self.i18n.current.clone();
                        for (code, name) in langs {
                            if ui.selectable_label(code == cur, name).clicked() {
                                self.prefs.language = code.clone();
                                self.i18n.set_language(&code);
                                self.save_prefs();
                            }
                        }
                        ui.separator();
                        ui.heading("Voice");
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut self.voice_mode, Activation::PushToTalk, "PTT");
                            ui.radio_value(&mut self.voice_mode, Activation::Vad, "VAD");
                            ui.radio_value(&mut self.voice_mode, Activation::Continuous, "Open");
                        });
                        ui.checkbox(&mut self.denoise, "RNNoise suppression");
                        if self.voice_mode == Activation::Vad {
                            ui.add(
                                egui::Slider::new(&mut self.threshold, -80.0..=-5.0)
                                    .text("VAD dBFS"),
                            );
                        }
                        if ui.button(self.i18n.t("Apply")).clicked() {
                            let _ = self.tx.send(Cmd::SetAudio {
                                mode: self.voice_mode,
                                denoise: self.denoise,
                                threshold: self.threshold,
                            });
                        }
                        ui.separator();
                        ui.heading(self.i18n.t("Mods & Themes"));
                        let mut reload = false;
                        let mut save_mods = false;
                        if ui.button(self.i18n.t("Create Sample Mod")).clicked() {
                            let _ = self.mods.create_sample_mod();
                            reload = true;
                        }
                        for m in &mut self.mods.mods {
                            if ui.checkbox(&mut m.enabled, &m.manifest.name).changed() {
                                if m.enabled {
                                    self.prefs.disabled_mods.remove(&m.manifest.id);
                                } else {
                                    self.prefs.disabled_mods.insert(m.manifest.id.clone());
                                }
                                save_mods = true;
                                reload = true;
                            }
                        }
                        if save_mods {
                            self.save_prefs();
                        }
                        if reload {
                            self.reload_mods(ctx);
                        }
                        ui.separator();
                        ui.colored_label(dim, format!("UID: {}", self.uid));
                    }
                });
        });
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: android_activity::AndroidApp) {
    platform::ACTIVITY.with(|a| {
        let _ = a.set(app.clone());
    });
    if let Some(dir) = app.internal_data_path() {
        // SAFETY: called once at startup before any worker threads are spawned.
        unsafe { std::env::set_var("CABER_DATA_DIR", dir) };
    }
    let mut options = eframe::NativeOptions::default();
    options.android_app = Some(app);
    let _ = eframe::run_native(
        "Caber",
        options,
        Box::new(|cc| Ok(Box::new(MobileApp::new(cc.egui_ctx.clone())))),
    );
}
