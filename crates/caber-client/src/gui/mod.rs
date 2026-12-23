mod admin;
mod bridge;
mod files;
mod settings;
mod tab;

use super::*;
use admin::Admin;
use bridge::{Bridge, Cmd, Live, Notice, View};
use caber_client::{
    files::Transfers,
    i18n::I18n,
    mods::{ModAction, ModContext, ModManager, ThemePalette},
    session::State,
};
use caber_proto::identity::Identity;
use eframe::egui::{
    self, Color32 as Color, CornerRadius, RichText as Text, Stroke, Ui, ViewportCommand as Window,
};
use egui_phosphor::regular as icon;
use settings::{Settings, SettingsTab};
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    sync::Arc,
    time::Instant,
};
use tab::Tab;

const BG: Color = Color::from_rgb(10, 16, 24);
const ACCENT: Color = Color::from_rgb(56, 142, 224);
const MINT: Color = Color::from_rgb(152, 219, 190);
const GREEN: Color = Color::from_rgb(122, 214, 174);
const RED: Color = Color::from_rgb(244, 118, 130);
const DIM: Color = Color::from_rgb(142, 166, 182);
const INK: Color = Color::from_rgb(220, 234, 238);

fn rgb(c: [u8; 3]) -> Color {
    Color::from_rgb(c[0], c[1], c[2])
}

fn apply_theme(ctx: &egui::Context, p: &ThemePalette) {
    ctx.set_theme(egui::Theme::Dark);
    let mut v = egui::Visuals::dark();
    v.panel_fill = rgb(p.panel);
    v.window_fill = rgb(p.panel);
    v.window_corner_radius = CornerRadius::same(10);
    v.window_stroke = Stroke::new(1.0_f32, rgb(p.border));
    v.menu_corner_radius = CornerRadius::same(8);
    v.extreme_bg_color = rgb(p.bg);
    v.faint_bg_color = rgb(p.faint_bg);
    v.selection.bg_fill = rgb(p.selection);
    v.selection.stroke = Stroke::new(1.0_f32, rgb(p.mint));
    v.hyperlink_color = rgb(p.mint);
    v.widgets.noninteractive.corner_radius = CornerRadius::same(6);
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, rgb(p.border));
    v.widgets.noninteractive.fg_stroke.color = rgb(p.ink);
    v.widgets.inactive.corner_radius = CornerRadius::same(6);
    v.widgets.inactive.fg_stroke.color = rgb(p.ink);
    v.widgets.inactive.weak_bg_fill = rgb(p.btn_inactive);
    v.widgets.inactive.bg_fill = rgb(p.btn_inactive);
    v.widgets.hovered.corner_radius = CornerRadius::same(6);
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, rgb(p.mint));
    v.widgets.hovered.weak_bg_fill = rgb(p.btn_hovered);
    v.widgets.hovered.bg_fill = rgb(p.btn_hovered);
    v.widgets.active.corner_radius = CornerRadius::same(6);
    v.widgets.active.weak_bg_fill = rgb(p.btn_active);
    v.widgets.active.bg_fill = rgb(p.btn_active);
    ctx.set_visuals(v);
}

fn theme(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    ctx.set_fonts(fonts);
    apply_theme(ctx, &ThemePalette::default());
    ctx.style_mut(|s| {
        s.spacing.window_margin = egui::Margin::same(14);
        s.spacing.item_spacing = egui::vec2(8., 6.);
        s.spacing.button_padding = egui::vec2(10., 5.);
        s.spacing.interact_size.y = 26.;
        s.text_styles
            .insert(egui::TextStyle::Small, egui::FontId::proportional(12.));
        s.animation_time = 0.08;
    });
}
fn card<R>(ui: &mut Ui, add_contents: impl FnOnce(&mut Ui) -> R) -> R {
    let v = ui.visuals();
    egui::Frame::NONE
        .fill(v.faint_bg_color)
        .stroke(Stroke::new(
            1.0_f32,
            v.widgets.noninteractive.bg_stroke.color,
        ))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(egui::Margin::same(12))
        .show(ui, add_contents)
        .inner
}
fn pill_tab(ui: &mut Ui, selected: bool, label: &str) -> egui::Response {
    let fill = if selected {
        Color::from_rgb(30, 74, 112)
    } else {
        Color::from_rgb(20, 32, 46)
    };
    let stroke = if selected {
        Stroke::new(1.0_f32, MINT)
    } else {
        Stroke::new(1.0_f32, Color::from_rgb(36, 56, 72))
    };
    let text = if selected {
        Text::new(label).color(Color::WHITE).strong()
    } else {
        Text::new(label).color(DIM)
    };
    ui.add(
        egui::Button::new(text)
            .fill(fill)
            .stroke(stroke)
            .corner_radius(CornerRadius::same(6)),
    )
}
fn badge(ui: &mut Ui, label: &str, color: Color) {
    egui::Frame::NONE
        .fill(Color::from_rgba_unmultiplied(
            color.r(),
            color.g(),
            color.b(),
            34,
        ))
        .stroke(Stroke::new(
            1.0_f32,
            Color::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 110),
        ))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(6, 1))
        .show(ui, |ui| {
            ui.label(Text::new(label).size(11.5).color(color).strong());
        });
}
fn section(ui: &mut Ui, title: &str) {
    ui.add_space(6.);
    ui.separator();
    ui.add_space(4.);
    ui.label(Text::new(title).size(14.5).strong().color(MINT));
}
fn primary(ui: &mut Ui, label: &str) -> bool {
    ui.add(
        egui::Button::new(Text::new(label).color(Color::WHITE).strong())
            .fill(Color::from_rgb(39, 114, 194))
            .stroke(Stroke::new(1.0_f32, ACCENT))
            .corner_radius(CornerRadius::same(6))
            .min_size(egui::vec2(0., 30.)),
    )
    .clicked()
}
fn tool(ui: &mut Ui, glyph: &str, hint: &str, color: Color) -> egui::Response {
    ui.add(
        egui::Button::new(Text::new(glyph).size(17.).color(color))
            .frame(false)
            .min_size(egui::vec2(26., 26.)),
    )
    .on_hover_text(hint)
}
fn menu(ui: &mut Ui, label: &str) -> bool {
    let clicked = ui.button(label).clicked();
    if clicked {
        ui.close_menu();
    }
    clicked
}
pub fn run(args: Args) -> Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let _guard = rt.enter();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1080., 710.])
            .with_min_inner_size([760., 520.]),
        ..Default::default()
    };
    if !caber_ui::use_gl() {
        return caber_ui::run(options.viewport.with_title("Caber"), move |ctx| {
            theme(ctx);
            let mut app = App::new(ctx.clone(), args)?;
            Ok(Box::new(move |ctx| app.show(ctx)))
        });
    }
    eframe::run_native(
        "Caber",
        options,
        Box::new(move |cc| {
            theme(&cc.egui_ctx);
            Ok(Box::new(App::new(cc.egui_ctx.clone(), args)?))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

#[derive(Clone)]
struct Login {
    server: Bookmark,
    password: String,
    bookmark: String,
}
impl Default for Login {
    fn default() -> Self {
        Self {
            server: Bookmark {
                address: String::new(),
                nick: "User".into(),
                fingerprint: String::new(),
                protocol: caber_client::profile::Protocol::Caber,
            },
            password: String::new(),
            bookmark: String::new(),
        }
    }
}
struct Entry {
    login: Login,
    status: String,
    failed: bool,
    pin: Option<String>,
    tab: Tab,
    unread: bool,
}
struct App {
    bridge: Bridge,
    dir: PathBuf,
    identity: PathBuf,
    uid: Uid,
    prefs: Preferences,
    i18n: I18n,
    mods: ModManager,
    mods_open: bool,
    settings: Settings,
    configure: bool,
    identities: bool,
    login: Option<Login>,
    tabs: BTreeMap<u64, Entry>,
    next: u64,
    selected: u64,
    error: String,
    tray: bool,
    hidden: bool,
    held: bool,
    key_ptt_held: bool,
    ptt_label: String,
}
impl App {
    fn new(ctx: egui::Context, args: Args) -> Result<Self> {
        let paths = Paths::discover()?;
        paths.create()?;
        let prefs = Preferences::load(&paths.config)?;
        let id = profile::identity(&paths, args.identity.as_deref())?;
        let uid = id.uid();
        let identity = args
            .identity
            .clone()
            .unwrap_or_else(|| paths.config.join("default.caberid"));
        let mut settings: Settings = match fs::read_to_string(paths.config.join("audio.toml")) {
            Ok(text) => toml::from_str(&text)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            Err(e) => return Err(e.into()),
        };
        settings.overrides(&args);
        // Settings edits take effect on restart. Wayland may override the requested key.
        let ptt_label = if args.no_desktop || std::env::var_os("WAYLAND_DISPLAY").is_some() {
            "Hold PTT".into()
        } else {
            format!("Hold PTT · {}", settings.ptt)
        };
        let bridge = Bridge::new(
            ctx.clone(),
            id,
            (!args.no_desktop).then(|| settings.hotkeys()),
            prefs.volume.clone(),
        );
        let mods = ModManager::load(&paths.config, &prefs.disabled_mods);
        let mut i18n = I18n::new(if prefs.language.is_empty() {
            "en"
        } else {
            &prefs.language
        });
        i18n.load_dir(&paths.config.join("locales"));
        for loc in mods.locales() {
            i18n.register(loc.code.clone(), loc.name.clone(), loc.strings.clone());
        }
        if !prefs.language.is_empty() {
            i18n.set_language(&prefs.language);
        }
        apply_theme(&ctx, &mods.active_theme());
        let mut app = Self {
            bridge,
            dir: paths.config,
            identity,
            uid,
            prefs,
            i18n,
            mods,
            mods_open: false,
            settings,
            configure: false,
            identities: false,
            login: None,
            tabs: BTreeMap::new(),
            next: 0,
            selected: 0,
            error: String::new(),
            tray: false,
            hidden: false,
            held: false,
            key_ptt_held: false,
            ptt_label,
        };
        if !args.no_audio {
            app.send(Cmd::Configure(Some(app.settings.clone())));
        }
        let pin = match args.cert {
            Some(p) => profile::fingerprint(&p)?,
            None => args.pin.unwrap_or_default(),
        };
        for address in args.servers {
            let mut login = Login::default();
            if let Some(name) = address.strip_prefix('@') {
                login.server = app
                    .prefs
                    .servers
                    .get(name)
                    .context("Unknown bookmark")?
                    .clone();
                login.bookmark = name.into();
            } else {
                let is_ts = args.ts3 || caber_client::ts3::looks_like_ts_address(&address);
                login.server.address = address;
                login.server.fingerprint = if is_ts { String::new() } else { pin.clone() };
                login.server.protocol = if is_ts {
                    caber_client::profile::Protocol::TeamSpeak
                } else {
                    caber_client::profile::Protocol::Caber
                };
                login.bookmark = args.save.clone().unwrap_or_default();
            }
            if let Some(nick) = &args.nick {
                login.server.nick = nick.clone();
            }
            if args.password {
                app.login = Some(login);
                break;
            }
            app.connect(login);
        }
        Ok(app)
    }
    fn send(&self, c: Cmd) {
        let _ = self.bridge.tx.send(c);
    }
    fn connect(&mut self, mut l: Login) {
        if self.tabs.len() >= 16 {
            self.error = "Maximum of 16 servers reached".into();
            return;
        }
        l.server.address = l.server.address.trim().into();
        l.server.fingerprint = l.server.fingerprint.trim().into();
        self.next += 1;
        self.send(Cmd::Connect(
            l.server.clone(),
            (!l.password.is_empty()).then(|| l.password.clone()),
        ));
        self.tabs.insert(
            self.next,
            Entry {
                login: l,
                status: "Connecting…".into(),
                failed: false,
                pin: None,
                tab: Tab::default(),
                unread: false,
            },
        );
        if self.selected == 0 || self.tabs.len() == 1 {
            self.select(self.next);
        }
    }
    fn select(&mut self, id: u64) {
        self.selected = id;
        self.send(Cmd::Select(id));
    }
    fn close(&mut self, id: u64) {
        self.send(Cmd::Close(id));
        self.tabs.remove(&id);
        if self.selected == id {
            self.select(self.tabs.keys().next().copied().unwrap_or(0));
        }
    }
    fn save(&mut self) {
        if let Err(e) = self.prefs.save(&self.dir) {
            self.error = e.to_string();
        }
    }
    fn notices(&mut self, ctx: &egui::Context) {
        while let Ok(n) = self.bridge.rx.try_recv() {
            match n {
                Notice::Tray => self.tray = true,
                Notice::Selected(id) => {
                    if self.tabs.contains_key(&id) {
                        self.selected = id;
                    }
                }
                Notice::Quit => ctx.send_viewport_cmd(Window::Close),
                Notice::Restore => {
                    self.hidden = false;
                    ctx.send_viewport_cmd(Window::Visible(true));
                    ctx.send_viewport_cmd(Window::Minimized(false));
                    ctx.send_viewport_cmd(Window::Focus);
                }
                Notice::Error(s) => self.error = s,
                Notice::Online(id) => {
                    if let Some(e) = self.tabs.get_mut(&id) {
                        e.login.password.clear();
                        e.tab = Tab::default();
                        let mod_ctx = ModContext {
                            nick: &e.login.server.nick,
                            channel: "",
                            server: &e.login.server.address,
                            args: "",
                        };
                        for act in self.mods.match_hooks("connect", "", &mod_ctx) {
                            if let ModAction::Log(msg) = act {
                                e.tab.log(msg);
                            }
                        }
                        if !e.login.bookmark.trim().is_empty() {
                            self.prefs
                                .servers
                                .insert(e.login.bookmark.trim().into(), e.login.server.clone());
                            self.save();
                        }
                    }
                }
                Notice::Offline(id, msg, retry, pin) => {
                    if let Some(e) = self.tabs.get_mut(&id) {
                        e.status = if pin.is_some() {
                            "Server certificate not yet verified".into()
                        } else if retry {
                            format!("{msg} · Reconnecting…")
                        } else {
                            msg
                        };
                        e.failed = !retry;
                        e.pin = pin;
                        e.tab = Tab::default();
                    }
                }
                Notice::Log(id, s) => {
                    if let Some(e) = self.tabs.get_mut(&id) {
                        e.unread = self.selected != id;
                        e.tab.log(s);
                    }
                }
                Notice::Info(id, i) => {
                    if let Some(e) = self.tabs.get_mut(&id) {
                        e.tab.info = Some(i);
                    }
                }
            }
        }
    }
    fn bookmark(&mut self, name: String) {
        self.login = Some(Login {
            server: self.prefs.servers[&name].clone(),
            bookmark: name,
            password: String::new(),
        });
    }
    fn connection(&mut self, ctx: &egui::Context) {
        let Some(mut l) = self.login.take() else {
            return;
        };
        let mut open = true;
        let mut go = false;
        egui::Window::new("Connect to Server")
            .open(&mut open)
            .collapsible(false)
            .default_width(420.)
            .vscroll(true)
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 6.;
                ui.style_mut().spacing.text_edit_width = ui.available_width();
                ui.horizontal(|ui| {
                    ui.label("Protocol");
                    ui.selectable_value(
                        &mut l.server.protocol,
                        caber_client::profile::Protocol::Caber,
                        "Caber (QUIC)",
                    );
                    ui.selectable_value(
                        &mut l.server.protocol,
                        caber_client::profile::Protocol::TeamSpeak,
                        "TeamSpeak 3",
                    );
                });
                ui.label("Server address");
                let hint = match l.server.protocol {
                    caber_client::profile::Protocol::Caber => "voice.example.org:9987",
                    caber_client::profile::Protocol::TeamSpeak => "ts.example.org:9987",
                };
                let address = ui.add(
                    egui::TextEdit::singleline(&mut l.server.address).hint_text(hint),
                );
                if address.changed() {
                    l.server.fingerprint.clear();
                    if caber_client::ts3::looks_like_ts_address(&l.server.address) {
                        l.server.protocol = caber_client::profile::Protocol::TeamSpeak;
                    }
                }
                ui.label("Nickname");
                ui.text_edit_singleline(&mut l.server.nick);
                ui.label("Server password (optional)");
                ui.add(
                    egui::TextEdit::singleline(&mut l.password)
                        .password(true)
                        .hint_text("Not saved"),
                );
                ui.label("Bookmark name");
                ui.add(
                    egui::TextEdit::singleline(&mut l.bookmark)
                        .hint_text("Leave empty to not save"),
                );
                ui.separator();
                if l.server.protocol == caber_client::profile::Protocol::Caber {
                    ui.horizontal(|ui| {
                        ui.label("Certificate fingerprint · BLAKE3");
                        if ui.button("Open cert.der").clicked() {
                            if let Some(path) = rfd::FileDialog::new()
                                .add_filter("Certificate", &["der"])
                                .pick_file()
                            {
                                match profile::fingerprint(&path) {
                                    Ok(p) => l.server.fingerprint = p,
                                    Err(e) => self.error = e.to_string(),
                                }
                            }
                        }
                    });
                    ui.add(
                        egui::TextEdit::singleline(&mut l.server.fingerprint)
                            .hint_text("Prompt for fingerprint on connect"),
                    );
                } else {
                    ui.colored_label(
                        DIM,
                        "Connects to TeamSpeak 3 servers via UDP (tsclientlib). A persistent TS3 identity is created automatically.",
                    );
                }
                ui.add_space(8.);
                ui.add_enabled_ui(
                    !l.server.address.trim().is_empty() && !l.server.nick.trim().is_empty(),
                    |ui| {
                        go = primary(ui, "Connect");
                    },
                );
            });
        if go {
            self.connect(l);
            self.select(self.next);
        } else if open {
            self.login = Some(l);
        }
    }
    fn identities(&mut self, ctx: &egui::Context) {
        let mut open = self.identities;
        egui::Window::new("Client Key · Identity")
            .vscroll(true)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.label(self.identity.display().to_string());
                ui.monospace(self.uid.to_string());
                if ui.button("Copy UID").clicked() {
                    ctx.copy_text(self.uid.to_string());
                }
                ui.colored_label(DIM, "File contains an unencrypted private key.");
                if ui.button("Export copy…").clicked() {
                    if let Some(p) = rfd::FileDialog::new()
                        .set_file_name("backup.caberid")
                        .save_file()
                    {
                        if let Err(e) = Identity::import(&self.identity).and_then(|i| i.export(p)) {
                            self.error = e.to_string();
                        }
                    }
                }
                ui.separator();
                ui.label("Close all tabs to switch keys. Selection lasts until exit.");
                ui.add_enabled_ui(self.tabs.is_empty(), |ui| {
                    let path = if ui.button("Import…").clicked() {
                        rfd::FileDialog::new()
                            .add_filter("Identity", &["caberid"])
                            .pick_file()
                    } else if ui.button("Create new…").clicked() {
                        rfd::FileDialog::new()
                            .set_file_name("new.caberid")
                            .save_file()
                            .filter(|p| match Identity::generate().export(p) {
                                Ok(()) => true,
                                Err(e) => {
                                    self.error = e.to_string();
                                    false
                                }
                            })
                    } else if ui.button("Use default").clicked() {
                        Some(self.dir.join("default.caberid"))
                    } else {
                        None
                    };
                    if let Some(p) = path {
                        match Identity::import(&p) {
                            Ok(id) => {
                                self.uid = id.uid();
                                self.identity = p;
                                self.send(Cmd::Identity(id));
                            }
                            Err(e) => self.error = e.to_string(),
                        }
                    }
                });
            });
        self.identities = open;
    }
    fn reload_mods(&mut self, ctx: &egui::Context) {
        self.mods = ModManager::load(&self.dir, &self.prefs.disabled_mods);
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
        apply_theme(ctx, &self.mods.active_theme());
    }
    fn mods_window(&mut self, ctx: &egui::Context) {
        let mut open = self.mods_open;
        if !open {
            return;
        }
        let mut changed = false;
        let mut reload = false;
        let title = self.i18n.t("Mods & Themes").to_owned();
        egui::Window::new(title)
            .open(&mut open)
            .default_width(500.)
            .vscroll(true)
            .show(ctx, |ui| {
                ui.colored_label(DIM, self.mods.dir.display().to_string());
                ui.horizontal(|ui| {
                    if ui.button(self.i18n.t("Reload Mods")).clicked() {
                        reload = true;
                    }
                    if ui.button(self.i18n.t("Create Sample Mod")).clicked() {
                        match self.mods.create_sample_mod() {
                            Ok(_) => reload = true,
                            Err(e) => self.error = e.to_string(),
                        }
                    }
                    if ui.button(self.i18n.t("Open Mods Folder")).clicked() {
                        #[cfg(target_os = "linux")]
                        let _ = std::process::Command::new("xdg-open")
                            .arg(&self.mods.dir)
                            .spawn();
                        #[cfg(windows)]
                        let _ = std::process::Command::new("explorer")
                            .arg(&self.mods.dir)
                            .spawn();
                    }
                });
                ui.separator();
                if !self.mods.errors.is_empty() {
                    for err in &self.mods.errors {
                        ui.colored_label(RED, err);
                    }
                    ui.separator();
                }
                if self.mods.mods.is_empty() {
                    ui.label(self.i18n.t("No mods installed yet."));
                    ui.colored_label(
                        DIM,
                        self.i18n
                            .t("Place mod folders with mod.toml in the mods directory."),
                    );
                }
                for m in &mut self.mods.mods {
                    ui.group(|ui| {
                        ui.horizontal(|ui| {
                            if ui
                                .checkbox(&mut m.enabled, Text::new(&m.manifest.name).strong())
                                .changed()
                            {
                                if m.enabled {
                                    self.prefs.disabled_mods.remove(&m.manifest.id);
                                } else {
                                    self.prefs.disabled_mods.insert(m.manifest.id.clone());
                                }
                                changed = true;
                            }
                            ui.colored_label(DIM, format!("v{}", m.manifest.version));
                            if !m.manifest.author.is_empty() {
                                ui.colored_label(DIM, format!("by {}", m.manifest.author));
                            }
                        });
                        if !m.manifest.description.is_empty() {
                            ui.label(&m.manifest.description);
                        }
                        let mut tags = Vec::new();
                        if m.manifest.theme.is_some() {
                            tags.push("Theme");
                        }
                        if m.manifest.locale.is_some() {
                            tags.push("Locale");
                        }
                        if !m.manifest.commands.is_empty() {
                            tags.push("Commands");
                        }
                        if !m.manifest.hooks.is_empty() {
                            tags.push("Hooks");
                        }
                        if !tags.is_empty() {
                            ui.colored_label(MINT, tags.join(" · "));
                        }
                    });
                }
            });
        self.mods_open = open;
        if changed {
            self.save();
            reload = true;
        }
        if reload {
            self.reload_mods(ctx);
        }
    }
}

impl App {
    fn toolbar(&mut self, ctx: &egui::Context, live: &Live) {
        let id = self.selected;
        egui::TopBottomPanel::top("menu").show(ctx, |ui| {
            egui::menu::bar(ui, |ui| {
                ui.label(
                    Text::new(format!("{}  Caber", icon::WAVEFORM))
                        .strong()
                        .color(INK)
                        .size(16.),
                );
                ui.separator();
                let lbl_conn = self.i18n.t("Connections").to_owned();
                let lbl_bm = self.i18n.t("Bookmarks").to_owned();
                let lbl_set = self.i18n.t("Settings").to_owned();
                ui.menu_button(lbl_conn, |ui| {
                    if menu(ui, self.i18n.t("Connect…  Ctrl+K")) {
                        self.login = Some(Login::default());
                    }
                    if id != 0 && menu(ui, self.i18n.t("Disconnect")) {
                        self.close(id);
                    }
                    if menu(ui, self.i18n.t("Quit")) {
                        ctx.send_viewport_cmd(Window::Close);
                    }
                });
                ui.menu_button(lbl_bm, |ui| {
                    if let Some(e) = self.tabs.get(&id) {
                        if live.views.contains_key(&id) && menu(ui, "Save current server") {
                            self.prefs
                                .servers
                                .insert(e.login.server.address.clone(), e.login.server.clone());
                            self.save();
                        }
                    }
                    if self.prefs.servers.is_empty() {
                        ui.weak(self.i18n.t("No saved bookmarks yet."));
                    }
                    for name in self.prefs.servers.keys().cloned().collect::<Vec<_>>() {
                        ui.horizontal(|ui| {
                            if menu(ui, &name) {
                                self.bookmark(name.clone());
                            }
                            if tool(ui, icon::X, "Delete bookmark", DIM).clicked() {
                                self.prefs.servers.remove(&name);
                                self.save();
                            }
                        });
                    }
                });
                let mut picked_lang: Option<String> = None;
                let langs = self.i18n.available();
                let cur_lang = self.i18n.current.clone();
                ui.menu_button(lbl_set, |ui| {
                    if menu(ui, self.i18n.t("Audio & Keys…")) {
                        self.settings.tab = SettingsTab::Audio;
                        self.configure = true;
                    }
                    if menu(ui, "Fast Keybinds…") {
                        self.settings.tab = SettingsTab::Hotkeys;
                        self.configure = true;
                    }
                    if menu(ui, self.i18n.t("Identity…")) {
                        self.identities = true;
                    }
                    if menu(ui, self.i18n.t("Mods & Themes…")) {
                        self.mods_open = true;
                    }
                    ui.menu_button(
                        format!("{} ({})", self.i18n.t("Language"), self.i18n.current_name()),
                        |ui| {
                            for (code, name) in &langs {
                                if ui.selectable_label(*code == cur_lang, name).clicked() {
                                    picked_lang = Some(code.clone());
                                    ui.close_menu();
                                }
                            }
                        },
                    );
                    if live.metrics.is_some() && menu(ui, "Disable audio devices") {
                        self.send(Cmd::Configure(None));
                    }
                });
                if let Some(lang) = picked_lang {
                    self.prefs.language = lang.clone();
                    self.i18n.set_language(&lang);
                    self.save();
                }
                if let (Some(e), Some(v)) = (self.tabs.get_mut(&id), live.views.get(&id)) {
                    e.tab.menus(ui, &v.state, &mut |p| {
                        let _ = self.bridge.tx.send(Cmd::Packet(id, v.generation, p));
                    });
                }
            });
            ui.separator();
            ui.horizontal(|ui| {
                if ui
                    .button(format!("{}  {}", icon::PLUG, self.i18n.t("Connect")))
                    .on_hover_text("Ctrl+K")
                    .clicked()
                {
                    self.login = Some(Login::default());
                }
                if id != 0 && tool(ui, icon::POWER, "Disconnect", RED).clicked() {
                    self.close(id);
                }
                ui.separator();
                let st = live.status;
                let mute_hint = if self.settings.mute_key.is_empty() {
                    "Microphone".to_owned()
                } else {
                    format!("Microphone · {}", self.settings.mute_key)
                };
                let deafen_hint = if self.settings.deafen_key.is_empty() {
                    "Sound".to_owned()
                } else {
                    format!("Sound · {}", self.settings.deafen_key)
                };
                let away_hint = if self.settings.away_key.is_empty() {
                    "Away".to_owned()
                } else {
                    format!("Away · {}", self.settings.away_key)
                };
                for (glyph, label, hint, off, cmd) in [
                    (
                        if st.muted {
                            icon::MICROPHONE_SLASH
                        } else {
                            icon::MICROPHONE
                        },
                        if st.muted { "Muted" } else { "Mic" },
                        mute_hint.as_str(),
                        st.muted,
                        Cmd::Action(Action::Mute),
                    ),
                    (
                        if st.deafened {
                            icon::SPEAKER_SLASH
                        } else {
                            icon::HEADPHONES
                        },
                        if st.deafened { "Deaf" } else { "Sound" },
                        deafen_hint.as_str(),
                        st.deafened,
                        Cmd::Action(Action::Deafen),
                    ),
                    (icon::MOON, "Away", away_hint.as_str(), st.away, Cmd::Away),
                ] {
                    let fill = if off {
                        Color::from_rgba_unmultiplied(RED.r(), RED.g(), RED.b(), 36)
                    } else {
                        Color::from_rgb(24, 38, 54)
                    };
                    let stroke = if off {
                        Stroke::new(1.0_f32, RED)
                    } else {
                        Stroke::new(1.0_f32, Color::from_rgb(42, 66, 86))
                    };
                    if ui
                        .add(
                            egui::Button::new(
                                Text::new(format!("{glyph}  {label}"))
                                    .color(if off { RED } else { INK })
                                    .size(13.5),
                            )
                            .fill(fill)
                            .stroke(stroke)
                            .corner_radius(CornerRadius::same(6)),
                        )
                        .on_hover_text(hint)
                        .clicked()
                    {
                        self.send(cmd);
                    }
                }
                let ptt_fill = if live.ptt {
                    Color::from_rgb(42, 138, 102)
                } else {
                    Color::from_rgb(27, 50, 74)
                };
                let ptt_stroke = if live.ptt {
                    Stroke::new(1.0_f32, GREEN)
                } else {
                    Stroke::new(1.0_f32, ACCENT)
                };
                let down = ui
                    .add_enabled(
                        live.active == Some(id) && live.metrics.is_some(),
                        egui::Button::new(
                            Text::new(if live.ptt {
                                format!("{}  Speaking…", icon::WAVEFORM)
                            } else {
                                format!("{}  {}", icon::WAVEFORM, self.ptt_label)
                            })
                            .color(Color::WHITE)
                            .strong(),
                        )
                        .fill(ptt_fill)
                        .stroke(ptt_stroke)
                        .corner_radius(CornerRadius::same(6)),
                    )
                    .is_pointer_button_down_on()
                    && ui.input(|i| i.focused);
                if down != self.held {
                    self.held = down;
                    self.send(Cmd::Action(Action::Ptt(down)));
                }
                if live.whisper {
                    if let Some(v) = live.views.get(&id) {
                        if ui.button(Text::new("Whisper ×").color(MINT)).clicked() {
                            self.send(Cmd::Whisper(id, v.generation, vec![]));
                        }
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if tool(ui, icon::GEAR, "Audio settings", DIM).clicked() {
                        self.settings.tab = SettingsTab::Audio;
                        self.configure = true;
                    }
                    if tool(ui, icon::KEYBOARD, "Fast Keybinds", MINT).clicked() {
                        self.settings.tab = SettingsTab::Hotkeys;
                        self.configure = true;
                    }
                    if self.tray && tool(ui, icon::TRAY, "Minimize to tray", DIM).clicked() {
                        if cfg!(target_os = "linux")
                            && std::env::var_os("WAYLAND_DISPLAY").is_some()
                        {
                            ctx.send_viewport_cmd(Window::Minimized(true));
                        } else {
                            self.hidden = true;
                            self.send(Cmd::Hidden(true));
                            ctx.send_viewport_cmd(Window::Visible(false));
                        }
                    }
                    if let (Some(e), Some(room)) = (
                        self.tabs.get_mut(&id),
                        live.views.get(&id).and_then(|v| v.state.room()),
                    ) {
                        if tool(ui, icon::FOLDER, "Channel files", MINT).clicked() {
                            e.tab.files.open(room.id);
                        }
                    }
                });
            });
            if !self.tabs.is_empty() {
                ui.separator();
                let mut select = None;
                let mut close = None;
                egui::ScrollArea::horizontal()
                    .id_salt("servers")
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            for (&n, e) in &mut self.tabs {
                                let online = live.views.get(&n);
                                if let Some(v) = online {
                                    if e.tab.changed(&v.state) && n != self.selected {
                                        e.unread = true;
                                    }
                                }
                                if n == self.selected {
                                    e.unread = false;
                                }
                                let name =
                                    online.map_or(&e.login.server.address, |v| &v.state.name);
                                ui.colored_label(
                                    if online.is_some() {
                                        GREEN
                                    } else if e.failed {
                                        RED
                                    } else {
                                        DIM
                                    },
                                    icon::RECORD,
                                );
                                if ui
                                    .selectable_label(
                                        n == self.selected,
                                        Text::new(name).color(if e.unread {
                                            GREEN
                                        } else {
                                            Color::WHITE
                                        }),
                                    )
                                    .on_hover_text(&e.login.server.address)
                                    .clicked()
                                {
                                    select = Some(n);
                                }
                                if tool(ui, icon::X, "Close tab", DIM).clicked() {
                                    close = Some(n);
                                }
                                ui.separator();
                            }
                            if tool(ui, icon::PLUS, "Connect to server", DIM).clicked() {
                                self.login = Some(Login::default());
                            }
                        })
                    });
                if let Some(n) = select {
                    self.select(n);
                }
                if let Some(n) = close {
                    self.close(n);
                }
            }
        });
    }
    fn landing(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(&ctx.style()).fill(BG))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.add_space((ui.available_height() * 0.13).min(88.));
                    ui.vertical_centered(|ui| {
                        ui.set_max_width(505.);
                        if let Some(e) = self.tabs.get(&self.selected) {
                            ui.heading(&e.login.server.address);
                            ui.add_space(10.);
                            ui.label(&e.status);
                            let mut l = e.login.clone();
                            if let Some(pin) = &e.pin {
                                if !l.server.fingerprint.is_empty() {
                                    ui.colored_label(
                                        RED,
                                        "Certificate changed! Previous fingerprint:",
                                    );
                                    ui.monospace(&l.server.fingerprint);
                                }
                                ui.label("Received BLAKE3 · verify via an independent channel");
                                ui.monospace(pin);
                                if primary(ui, "Fingerprint matches · continue") {
                                    l.server.fingerprint = pin.clone();
                                    self.close(self.selected);
                                    self.connect(l);
                                    self.select(self.next);
                                    return;
                                }
                            }
                            if e.failed && ui.button("Edit connection…").clicked() {
                                self.close(self.selected);
                                self.login = Some(l);
                            } else if ui.button("Close tab").clicked() {
                                self.close(self.selected);
                            }
                        } else {
                            card(ui, |ui| {
                                ui.vertical_centered(|ui| {
                                    ui.add_space(6.);
                                    ui.label(Text::new(icon::WAVEFORM).size(48.).color(MINT));
                                    ui.label(Text::new("Caber").size(28.).strong().color(INK));
                                    ui.add_space(4.);
                                    ui.colored_label(
                                        DIM,
                                        "Encrypted self-hosted VoIP & TeamSpeak 3 client",
                                    );
                                    ui.add_space(16.);
                                    ui.horizontal(|ui| {
                                        if primary(
                                            ui,
                                            &format!(
                                                "{}  Connect to Server   (Ctrl+K)",
                                                icon::PLUG
                                            ),
                                        ) {
                                            self.login = Some(Login::default());
                                        }
                                        if ui
                                            .button(format!("{}  Fast Keybinds", icon::KEYBOARD))
                                            .clicked()
                                        {
                                            self.settings.tab = SettingsTab::Hotkeys;
                                            self.configure = true;
                                        }
                                    });
                                    ui.add_space(4.);
                                });
                            });
                            if !self.prefs.servers.is_empty() {
                                ui.add_space(16.);
                                ui.label(
                                    Text::new("Saved Bookmarks").size(14.).strong().color(MINT),
                                );
                                ui.add_space(6.);
                                for (name, b) in &self.prefs.servers {
                                    card(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            let (proto_lbl, proto_col) = match b.protocol {
                                                caber_client::profile::Protocol::Caber => {
                                                    ("Caber", ACCENT)
                                                }
                                                caber_client::profile::Protocol::TeamSpeak => {
                                                    ("TS3", MINT)
                                                }
                                            };
                                            badge(ui, proto_lbl, proto_col);
                                            ui.label(Text::new(name).strong().color(INK));
                                            if name != &b.address {
                                                ui.colored_label(DIM, &b.address);
                                            }
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    if ui
                                                        .button(format!("{}  Connect", icon::PLUG))
                                                        .clicked()
                                                    {
                                                        self.login = Some(Login {
                                                            server: b.clone(),
                                                            bookmark: name.clone(),
                                                            password: String::new(),
                                                        });
                                                    }
                                                },
                                            );
                                        });
                                    });
                                }
                            }
                        }
                    });
                });
            });
    }
}
impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.show(ctx);
    }
}
impl App {
    fn handle_in_app_hotkeys(&mut self, ctx: &egui::Context) {
        let typing = ctx.wants_keyboard_input();
        let mask = self.bridge.hotkeys.registered_mask();
        let mods_match = |cur: egui::Modifiers, want: egui::Modifiers| {
            cur.ctrl == want.ctrl
                && cur.alt == want.alt
                && cur.shift == want.shift
                && cur.mac_cmd == want.mac_cmd
        };
        if (mask & desktop::SLOT_PTT) == 0 {
            let down = if typing {
                false
            } else if let Some((want_mods, key)) = settings::parse_egui_hotkey(&self.settings.ptt) {
                ctx.input(|i| i.focused && i.key_down(key) && mods_match(i.modifiers, want_mods))
            } else {
                false
            };
            if down != self.key_ptt_held {
                self.key_ptt_held = down;
                self.send(Cmd::Action(Action::Ptt(down)));
            }
        } else if self.key_ptt_held {
            self.key_ptt_held = false;
            self.send(Cmd::Action(Action::Ptt(false)));
        }
        if typing {
            return;
        }
        let toggles = [
            (
                desktop::SLOT_MUTE,
                self.settings.mute_key.clone(),
                Cmd::Action(Action::Mute),
            ),
            (
                desktop::SLOT_DEAFEN,
                self.settings.deafen_key.clone(),
                Cmd::Action(Action::Deafen),
            ),
            (
                desktop::SLOT_AWAY,
                self.settings.away_key.clone(),
                Cmd::Away,
            ),
            (
                desktop::SLOT_NEXT,
                self.settings.next_server_key.clone(),
                Cmd::Action(Action::Next),
            ),
        ];
        for (bit, spec, cmd) in toggles {
            if (mask & bit) != 0 {
                continue;
            }
            if let Some((want_mods, key)) = settings::parse_egui_hotkey(&spec) {
                let fired = ctx.input_mut(|i| {
                    mods_match(i.modifiers, want_mods) && i.consume_key(want_mods, key)
                });
                if fired {
                    self.send(cmd);
                }
            }
        }
    }
    fn show(&mut self, ctx: &egui::Context) {
        self.notices(ctx);
        if self.hidden {
            return;
        }
        let live = self.bridge.live.borrow().clone();
        if !self.settings.is_capturing() {
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::K)) {
                self.login = Some(Login::default());
            }
            self.handle_in_app_hotkeys(ctx);
        }
        self.toolbar(ctx, &live);
        let id = self.selected;
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.horizontal(|ui| {
                if let Some(stats) = live.stats.get(&id) {
                    ui.colored_label(
                        GREEN,
                        format!("{} {}", icon::RECORD, self.i18n.t("Connected")),
                    );
                    ui.separator();
                    ui.label(format!(
                        "{} ms   ·   Loss {}/{}   ·   In {} KB   Out {} KB",
                        stats.rtt.as_millis(),
                        stats.lost_packets,
                        stats.sent_packets,
                        stats.rx_bytes / 1024,
                        stats.tx_bytes / 1024
                    ));
                    ctx.request_repaint_after(Duration::from_secs(2));
                } else {
                    ui.colored_label(DIM, self.i18n.t("Disconnected"));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.colored_label(
                        DIM,
                        if live.metrics.is_none() {
                            self.i18n.t("No audio")
                        } else if live.status.muted || live.status.away || live.status.deafened {
                            self.i18n.t("Mic muted")
                        } else {
                            "Audio active"
                        },
                    );
                    ui.separator();
                    if ui
                        .link(format!("UID  {}…", &self.uid.to_string()[..10]))
                        .clicked()
                    {
                        self.identities = true;
                    }
                });
            });
            if !self.error.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    if ui.small_button("×").clicked() {
                        self.error.clear();
                    }
                    ui.colored_label(RED, &self.error);
                });
            }
        });
        if let (Some(entry), Some(view)) = (self.tabs.get_mut(&id), live.views.get(&id)) {
            let link = tab::Link {
                id,
                view,
                live: &live,
                tx: &self.bridge.tx,
                mods: &self.mods,
            };
            if let Some((uid, percent)) = entry.tab.show(ctx, &link, &self.prefs) {
                self.prefs.volume.insert(uid.to_string(), percent);
                self.send(Cmd::Level(uid, percent));
                self.save();
            }
        } else {
            self.landing(ctx);
        }
        self.connection(ctx);
        self.identities(ctx);
        self.mods_window(ctx);
        if self.settings.show(ctx, &mut self.configure, live.metrics) {
            self.ptt_label = if self.settings.ptt.is_empty() {
                "Hold PTT".into()
            } else {
                format!("Hold PTT · {}", self.settings.ptt)
            };
            self.bridge.hotkeys.update(self.settings.hotkeys());
            self.send(Cmd::Configure(Some(self.settings.clone())));
            let result = (|| -> Result<()> {
                let temp = tempfile::NamedTempFile::new_in(&self.dir)?;
                fs::write(temp.path(), toml::to_string_pretty(&self.settings)?)?;
                temp.persist(self.dir.join("audio.toml"))?;
                Ok(())
            })();
            if let Err(e) = result {
                self.error = e.to_string();
            }
        }
    }
}
