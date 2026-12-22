mod admin;
mod bridge;
mod files;
mod settings;
mod tab;

use super::*;
use admin::Admin;
use bridge::{Bridge, Cmd, Live, Notice, View};
use eframe::egui::{self, Color32 as Color, RichText as Text, Ui, ViewportCommand as Window};
use egui_phosphor::regular as icon;
use settings::Settings;
use sorcery_client::{files::Transfers, session::State};
use sorcery_proto::identity::Identity;
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    sync::Arc,
    time::Instant,
};
use tab::Tab;

const BG: Color = Color::from_rgb(11, 12, 16);
const PANEL: Color = Color::from_rgb(18, 20, 28);
const ACCENT: Color = Color::from_rgb(139, 92, 246);
const LILAC: Color = Color::from_rgb(190, 166, 255);
const GREEN: Color = Color::from_rgb(16, 185, 129);
const RED: Color = Color::from_rgb(255, 123, 137);
const DIM: Color = Color::from_rgb(159, 166, 187);
const INK: Color = Color::from_rgb(222, 225, 237);

fn theme(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    ctx.set_fonts(fonts);
    ctx.set_theme(egui::Theme::Dark);
    let mut v = egui::Visuals::dark();
    v.panel_fill = PANEL;
    v.window_fill = PANEL;
    v.extreme_bg_color = BG;
    v.faint_bg_color = Color::from_rgb(26, 29, 40);
    v.selection.bg_fill = Color::from_rgb(52, 46, 77);
    v.selection.stroke = egui::Stroke::new(1_f32, Color::WHITE);
    v.hyperlink_color = LILAC;
    v.widgets.noninteractive.bg_stroke.color = Color::from_rgb(43, 46, 62);
    v.widgets.noninteractive.fg_stroke.color = INK;
    v.widgets.inactive.fg_stroke.color = INK;
    v.widgets.hovered.bg_stroke = egui::Stroke::new(1_f32, LILAC);
    v.widgets.inactive.weak_bg_fill = Color::from_rgb(34, 37, 51);
    v.widgets.hovered.weak_bg_fill = Color::from_rgb(47, 51, 68);
    v.widgets.active.weak_bg_fill = Color::from_rgb(61, 58, 84);
    ctx.set_visuals(v);
    ctx.style_mut(|s| {
        s.spacing.window_margin = egui::Margin::same(12);
        s.spacing.item_spacing = egui::vec2(8., 4.);
        s.spacing.button_padding = egui::vec2(8., 4.);
        s.spacing.interact_size.y = 24.;
        s.text_styles
            .insert(egui::TextStyle::Small, egui::FontId::proportional(12.));
        s.animation_time = 0.08;
    });
}
fn section(ui: &mut Ui, title: &str) {
    ui.add_space(4.);
    ui.separator();
    ui.add_space(4.);
    ui.label(Text::new(title).size(15.).strong());
}
fn primary(ui: &mut Ui, label: &str) -> bool {
    ui.add(
        egui::Button::new(Text::new(label).color(Color::WHITE).strong())
            .fill(Color::from_rgb(111, 67, 211)),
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
    if !sorcery_ui::use_gl() {
        return sorcery_ui::run(options.viewport.with_title("SorceryVoice"), move |ctx| {
            theme(ctx);
            let mut app = App::new(ctx.clone(), args)?;
            Ok(Box::new(move |ctx| app.show(ctx)))
        });
    }
    eframe::run_native(
        "SorceryVoice",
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
                nick: "Sorcerer".into(),
                fingerprint: String::new(),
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
            .unwrap_or_else(|| paths.config.join("default.sorceryid"));
        let mut settings: Settings = match fs::read_to_string(paths.config.join("audio.toml")) {
            Ok(text) => toml::from_str(&text)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            Err(e) => return Err(e.into()),
        };
        settings.overrides(&args);
        // Settings edits take effect on restart. Wayland may override the requested key.
        let ptt_label = if args.no_desktop || std::env::var_os("WAYLAND_DISPLAY").is_some() {
            "Удерживать PTT".into()
        } else {
            format!("Удерживать PTT · {}", settings.ptt)
        };
        let bridge = Bridge::new(
            ctx,
            id,
            (!args.no_desktop).then(|| settings.ptt.clone()),
            prefs.volume.clone(),
        );
        let mut app = Self {
            bridge,
            dir: paths.config,
            identity,
            uid,
            prefs,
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
                    .context("Неизвестная закладка")?
                    .clone();
                login.bookmark = name.into();
            } else {
                login.server.address = address;
                login.server.fingerprint = pin.clone();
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
            self.error = "Достигнут лимит в 16 серверов".into();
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
                status: "Подключение…".into(),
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
                            "Сертификат сервера ещё не подтверждён".into()
                        } else if retry {
                            format!("{msg} · Переподключение…")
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
        egui::Window::new("Подключение к серверу")
            .open(&mut open)
            .collapsible(false)
            .default_width(420.)
            .vscroll(true)
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 6.;
                ui.style_mut().spacing.text_edit_width = ui.available_width();
                ui.label("Адрес сервера");
                let address = ui.add(
                    egui::TextEdit::singleline(&mut l.server.address)
                        .hint_text("voice.example.org:9987"),
                );
                if address.changed() {
                    l.server.fingerprint.clear();
                }
                ui.label("Никнейм");
                ui.text_edit_singleline(&mut l.server.nick);
                ui.label("Пароль сервера (если нужен)");
                ui.add(
                    egui::TextEdit::singleline(&mut l.password)
                        .password(true)
                        .hint_text("Не сохраняется"),
                );
                ui.label("Имя закладки");
                ui.add(
                    egui::TextEdit::singleline(&mut l.bookmark)
                        .hint_text("Оставьте пустым, чтобы не сохранять"),
                );
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label("Отпечаток сертификата · BLAKE3");
                    if ui.button("Открыть cert.der").clicked() {
                        if let Some(path) = rfd::FileDialog::new()
                            .add_filter("Сертификат", &["der"])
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
                        .hint_text("Запросить отпечаток при подключении"),
                );
                ui.add_space(8.);
                ui.add_enabled_ui(
                    !l.server.address.trim().is_empty() && !l.server.nick.trim().is_empty(),
                    |ui| {
                        go = primary(ui, "Подключиться");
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
        egui::Window::new("Ключ клиента · Identity")
            .vscroll(true)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.label(self.identity.display().to_string());
                ui.monospace(self.uid.to_string());
                if ui.button("Копировать UID").clicked() {
                    ctx.copy_text(self.uid.to_string());
                }
                ui.colored_label(DIM, "Файл содержит секретный ключ без шифрования.");
                if ui.button("Экспортировать копию…").clicked() {
                    if let Some(p) = rfd::FileDialog::new()
                        .set_file_name("backup.sorceryid")
                        .save_file()
                    {
                        if let Err(e) = Identity::import(&self.identity).and_then(|i| i.export(p)) {
                            self.error = e.to_string();
                        }
                    }
                }
                ui.separator();
                ui.label("Для смены ключа закройте вкладки. Выбор действует до выхода.");
                ui.add_enabled_ui(self.tabs.is_empty(), |ui| {
                    let path = if ui.button("Импортировать…").clicked() {
                        rfd::FileDialog::new()
                            .add_filter("Identity", &["sorceryid"])
                            .pick_file()
                    } else if ui.button("Создать новый…").clicked() {
                        rfd::FileDialog::new()
                            .set_file_name("new.sorceryid")
                            .save_file()
                            .filter(|p| match Identity::generate().export(p) {
                                Ok(()) => true,
                                Err(e) => {
                                    self.error = e.to_string();
                                    false
                                }
                            })
                    } else if ui.button("Использовать основной").clicked() {
                        Some(self.dir.join("default.sorceryid"))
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
}

impl App {
    fn toolbar(&mut self, ctx: &egui::Context, live: &Live) {
        let id = self.selected;
        egui::TopBottomPanel::top("menu").show(ctx, |ui| {
            egui::menu::bar(ui, |ui| {
                ui.label(
                    Text::new(format!("{}  SorceryVoice", icon::WAVEFORM))
                        .strong()
                        .color(INK)
                        .size(16.),
                );
                ui.separator();
                ui.menu_button("Соединения", |ui| {
                    if menu(ui, "Подключиться…    Ctrl+K") {
                        self.login = Some(Login::default());
                    }
                    if id != 0 && menu(ui, "Отключиться") {
                        self.close(id);
                    }
                    if menu(ui, "Выход") {
                        ctx.send_viewport_cmd(Window::Close);
                    }
                });
                ui.menu_button("Закладки", |ui| {
                    if let Some(e) = self.tabs.get(&id) {
                        if live.views.contains_key(&id) && menu(ui, "Сохранить текущий сервер")
                        {
                            self.prefs
                                .servers
                                .insert(e.login.server.address.clone(), e.login.server.clone());
                            self.save();
                        }
                    }
                    if self.prefs.servers.is_empty() {
                        ui.weak("Сохранённых серверов нет");
                    }
                    for name in self.prefs.servers.keys().cloned().collect::<Vec<_>>() {
                        ui.horizontal(|ui| {
                            if menu(ui, &name) {
                                self.bookmark(name.clone());
                            }
                            if tool(ui, icon::X, "Удалить закладку", DIM).clicked() {
                                self.prefs.servers.remove(&name);
                                self.save();
                            }
                        });
                    }
                });
                ui.menu_button("Настройки", |ui| {
                    if menu(ui, "Аудио и клавиши…") {
                        self.configure = true;
                    }
                    if menu(ui, "Identity…") {
                        self.identities = true;
                    }
                    if live.metrics.is_some() && menu(ui, "Отключить аудиоустройства")
                    {
                        self.send(Cmd::Configure(None));
                    }
                });
                if let (Some(e), Some(v)) = (self.tabs.get_mut(&id), live.views.get(&id)) {
                    e.tab.menus(ui, &v.state, &mut |p| {
                        let _ = self.bridge.tx.send(Cmd::Packet(id, v.generation, p));
                    });
                }
            });
            ui.separator();
            ui.horizontal(|ui| {
                if ui
                    .button(format!("{}  Подключиться", icon::PLUG))
                    .on_hover_text("Ctrl+K")
                    .clicked()
                {
                    self.login = Some(Login::default());
                }
                if id != 0 && tool(ui, icon::POWER, "Отключиться", RED).clicked() {
                    self.close(id);
                }
                ui.separator();
                let st = live.status;
                for (glyph, hint, off, cmd) in [
                    (
                        if st.muted {
                            icon::MICROPHONE_SLASH
                        } else {
                            icon::MICROPHONE
                        },
                        "Микрофон · Ctrl+Shift+M",
                        st.muted,
                        Cmd::Action(Action::Mute),
                    ),
                    (
                        if st.deafened {
                            icon::SPEAKER_SLASH
                        } else {
                            icon::HEADPHONES
                        },
                        "Звук · Ctrl+Shift+D",
                        st.deafened,
                        Cmd::Action(Action::Deafen),
                    ),
                    (icon::MOON, "Отошёл", st.away, Cmd::Away),
                ] {
                    if tool(ui, glyph, hint, if off { RED } else { Color::WHITE }).clicked() {
                        self.send(cmd);
                    }
                }
                let down = ui
                    .add_enabled(
                        live.active == Some(id) && live.metrics.is_some(),
                        egui::Button::new(if live.ptt {
                            "Говорите…"
                        } else {
                            self.ptt_label.as_str()
                        }),
                    )
                    .is_pointer_button_down_on()
                    && ui.input(|i| i.focused);
                if down != self.held {
                    self.held = down;
                    self.send(Cmd::Action(Action::Ptt(down)));
                }
                if live.whisper {
                    if let Some(v) = live.views.get(&id) {
                        if ui.button(Text::new("Шёпот ×").color(LILAC)).clicked() {
                            self.send(Cmd::Whisper(id, v.generation, vec![]));
                        }
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if tool(ui, icon::GEAR, "Настройки звука", DIM).clicked() {
                        self.configure = true;
                    }
                    if self.tray && tool(ui, icon::TRAY, "Свернуть в трей", DIM).clicked()
                    {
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
                        if tool(ui, icon::FOLDER, "Файлы канала", LILAC).clicked() {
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
                                if tool(ui, icon::X, "Закрыть вкладку", DIM).clicked()
                                {
                                    close = Some(n);
                                }
                                ui.separator();
                            }
                            if tool(ui, icon::PLUS, "Подключиться к серверу", DIM).clicked()
                            {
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
                                        "Сертификат изменился! Прежний отпечаток:",
                                    );
                                    ui.monospace(&l.server.fingerprint);
                                }
                                ui.label("Полученный BLAKE3 · сверьте по независимому каналу");
                                ui.monospace(pin);
                                if primary(ui, "Отпечаток совпадает · продолжить")
                                {
                                    l.server.fingerprint = pin.clone();
                                    self.close(self.selected);
                                    self.connect(l);
                                    self.select(self.next);
                                    return;
                                }
                            }
                            if e.failed && ui.button("Изменить подключение…").clicked()
                            {
                                self.close(self.selected);
                                self.login = Some(l);
                            } else if ui.button("Закрыть вкладку").clicked() {
                                self.close(self.selected);
                            }
                        } else {
                            ui.label(Text::new(icon::WAVEFORM).size(44.).color(ACCENT));
                            ui.label(Text::new("SorceryVoice").size(26.).strong());
                            ui.add_space(4.);
                            ui.colored_label(DIM, "Введите адрес сервера или выберите закладку");
                            ui.add_space(16.);
                            if primary(ui, "Подключиться к серверу    Ctrl+K") {
                                self.login = Some(Login::default());
                            }
                            ui.add_space(16.);
                            if !self.prefs.servers.is_empty() {
                                ui.colored_label(DIM, "Закладки");
                            }
                            for (name, b) in &self.prefs.servers {
                                if ui
                                    .button(format!(
                                        "{}   {name}{}",
                                        icon::BOOKMARK,
                                        if name == &b.address {
                                            String::new()
                                        } else {
                                            format!("   ·   {}", b.address)
                                        }
                                    ))
                                    .clicked()
                                {
                                    self.login = Some(Login {
                                        server: b.clone(),
                                        bookmark: name.clone(),
                                        password: String::new(),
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
    fn show(&mut self, ctx: &egui::Context) {
        self.notices(ctx);
        if self.hidden {
            return;
        }
        let live = self.bridge.live.borrow().clone();
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::K)) {
            self.login = Some(Login::default());
        }
        self.toolbar(ctx, &live);
        let id = self.selected;
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.horizontal(|ui| {
                if let Some(stats) = live.stats.get(&id) {
                    ui.colored_label(GREEN, format!("{} Подключено", icon::RECORD));
                    ui.separator();
                    ui.label(format!(
                        "{} мс   ·   Потери {}/{}   ·   Вход {} КБ   Выход {} КБ",
                        stats.path.rtt.as_millis(),
                        stats.path.lost_packets,
                        stats.path.sent_packets,
                        stats.udp_rx.bytes / 1024,
                        stats.udp_tx.bytes / 1024
                    ));
                    ctx.request_repaint_after(Duration::from_secs(2));
                } else {
                    ui.colored_label(DIM, "Нет соединения");
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.colored_label(
                        DIM,
                        if live.metrics.is_none() {
                            "Без аудио"
                        } else if live.status.muted || live.status.away || live.status.deafened {
                            "Микрофон выключен"
                        } else {
                            "Аудио активно"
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
        if self.settings.show(ctx, &mut self.configure, live.metrics) {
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
