use crate::{
    backup,
    control::*,
    network::{self, Network},
    system,
};
use anyhow::{Result, bail};
use eframe::egui::{self, Color32, RichText, Ui};
use sorcery_proto::{
    admin::{Command, Reply, Stats},
    packets::{Ban, BanTarget, PasswordChange},
};
use sorcery_server::storage::{Config, Preset, load_config};
use std::{
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant},
};

const PURPLE: Color32 = Color32::from_rgb(139, 92, 246);
const GREEN: Color32 = Color32::from_rgb(16, 185, 129);
const BG: Color32 = Color32::from_rgb(11, 12, 16);
const PANEL: Color32 = Color32::from_rgb(18, 20, 28);
const PRESETS: [(Preset, &str, &str); 4] = [
    (
        Preset::Clan,
        "Игровой клан / Рейды",
        "Clan  •  Raid, Squad 1, Squad 2, AFK",
    ),
    (
        Preset::Friends,
        "Компания друзей",
        "Friends  •  Lounge, Music (128 кбит/с), AFK",
    ),
    (
        Preset::Esports,
        "Киберспорт / Команды",
        "Match  •  Team A, Team B, Spectators, AFK",
    ),
    (Preset::Empty, "Пустой сервер", "Только Lobby"),
];

pub fn run() -> Result<()> {
    let app = Manager::new()?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1060., 710.])
            .with_min_inner_size([800., 540.]),
        ..Default::default()
    };
    let theme = |ctx: &egui::Context| {
        let mut v = egui::Visuals::dark();
        v.panel_fill = PANEL;
        v.extreme_bg_color = Color32::from_rgb(28, 30, 42);
        v.selection.bg_fill = PURPLE;
        v.widgets.inactive.bg_fill = Color32::from_rgb(37, 39, 53);
        v.widgets.hovered.bg_fill = Color32::from_rgb(74, 54, 112);
        v.override_text_color = Some(Color32::from_rgb(226, 227, 240));
        ctx.set_theme(egui::Theme::Dark);
        ctx.style_mut_of(egui::Theme::Dark, |s| {
            s.visuals = v;
            s.spacing.item_spacing = egui::vec2(9., 8.);
            s.spacing.button_padding = egui::vec2(11., 6.);
        });
    };
    let title = "SorceryVoice  /  Server Manager";
    if !sorcery_ui::use_gl() {
        return sorcery_ui::run(options.viewport.with_title(title), move |ctx| {
            theme(ctx);
            let mut app = app;
            Ok(Box::new(move |ctx| app.show(ctx)))
        });
    }
    eframe::run_native(
        title,
        options,
        Box::new(move |cc| {
            theme(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

#[derive(PartialEq, Clone, Copy)]
enum Page {
    Setup,
    Template,
    Ready,
    Live,
    Config,
    Keys,
    Network,
    Archive,
    Import,
}
type Event = Box<dyn FnOnce(&mut Manager) + Send>;
struct Manager {
    profiles: Vec<PathBuf>,
    root: PathBuf,
    folder: String,
    archive: String,
    page: Page,
    config: Config,
    password: String,
    remove: bool,
    preset: Preset,
    key: String,
    group: u32,
    groups: Vec<(u32, String)>,
    reason: String,
    stats: Option<Stats>,
    cursor: u64,
    logs: Vec<String>,
    net: Option<(u16, Network)>,
    message: String,
    error: bool,
    state: String,
    busy: bool,
    polling: bool,
    next: Instant,
    epoch: u64,
    tx: mpsc::Sender<Event>,
    rx: mpsc::Receiver<Event>,
}

fn primary(ui: &mut Ui, label: &str) -> bool {
    ui.add(egui::Button::new(RichText::new(label).strong().color(Color32::WHITE)).fill(PURPLE))
        .clicked()
}
fn copy(ui: &mut Ui, value: &str) {
    ui.horizontal_wrapped(|ui| {
        ui.monospace(value);
        if ui.button("Копировать").clicked() {
            ui.ctx().copy_text(value.to_owned());
        }
    });
}
fn field(ui: &mut Ui, label: &str, value: &mut String) {
    ui.label(label);
    ui.add(egui::TextEdit::singleline(value).desired_width(f32::INFINITY));
}

impl Manager {
    fn new() -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let mut m = Self {
            profiles: profiles()?,
            root: default_root()?,
            folder: default_root()?.display().to_string(),
            archive: String::new(),
            page: Page::Setup,
            config: Config::default(),
            password: String::new(),
            remove: false,
            preset: Preset::Clan,
            key: String::new(),
            group: 2,
            groups: vec![],
            reason: String::new(),
            stats: None,
            cursor: 0,
            logs: vec![],
            net: None,
            message: String::new(),
            error: false,
            state: String::new(),
            busy: false,
            polling: false,
            next: Instant::now(),
            epoch: 0,
            tx,
            rx,
        };
        if let Some(root) = m.profiles.first().cloned() {
            m.select(root);
        }
        Ok(m)
    }
    fn clear(&mut self) {
        self.epoch += 1;
        self.polling = false;
        self.stats = None;
        self.cursor = 0;
        self.logs.clear();
        self.key.clear();
        self.password.clear();
        self.remove = false;
        self.net = None;
        self.groups.clear();
        self.message.clear();
        self.error = false;
        self.state = "Проверка…".into();
        self.next = Instant::now();
    }
    fn select(&mut self, root: PathBuf) {
        self.clear();
        self.archive = root.with_extension("sorcerybak").display().to_string();
        self.root = root;
        self.page = Page::Live;
        match load_config(&self.root) {
            Ok(config) => self.config = config,
            Err(e) => {
                self.config = Config::default();
                self.fail(e);
            }
        }
    }
    fn fail(&mut self, e: anyhow::Error) {
        self.message = format!("{e:#}");
        self.error = true;
    }
    fn job<T: Send + 'static>(
        &mut self,
        work: impl FnOnce(PathBuf) -> Result<T> + Send + 'static,
        done: impl FnOnce(&mut Self, T) + Send + 'static,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.message.clear();
        self.error = false;
        let tx = self.tx.clone();
        let root = self.root.clone();
        std::thread::spawn(move || {
            let result = work(root);
            let _ = tx.send(Box::new(move |m| {
                m.busy = false;
                m.next = Instant::now();
                match result {
                    Ok(value) => {
                        m.message = "Готово".into();
                        done(m, value)
                    }
                    Err(e) => m.fail(e),
                }
            }));
        });
    }
    fn poll(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.rx.try_recv() {
            event(self);
        }
        if self.busy || self.polling {
            ctx.request_repaint_after(Duration::from_millis(75));
            return;
        }
        if matches!(self.page, Page::Setup | Page::Template | Page::Import) {
            return;
        }
        if self.next > Instant::now() {
            ctx.request_repaint_after(self.next.saturating_duration_since(Instant::now()));
            return;
        }
        self.polling = true;
        let (tx, root, epoch, after, ctx) = (
            self.tx.clone(),
            self.root.clone(),
            self.epoch,
            self.cursor,
            ctx.clone(),
        );
        std::thread::spawn(move || {
            let result = (|| -> Result<_> {
                if !root.join("admin.addr").exists() {
                    return Ok(None);
                }
                let Reply::Status(stats) = request(&root, Command::Status)? else {
                    bail!("Ошибка Status")
                };
                let Reply::Logs { cursor, lines } = request(&root, Command::Logs { after })? else {
                    bail!("Ошибка Logs")
                };
                Ok(Some((stats, cursor, lines)))
            })();
            let _ = tx.send(Box::new(move |m| {
                if m.epoch != epoch {
                    return;
                }
                m.polling = false;
                m.next = Instant::now() + Duration::from_secs(1);
                m.stats = None;
                match result {
                    Ok(Some((stats, cursor, lines))) => {
                        m.state = "В сети".into();
                        m.stats = Some(stats);
                        m.cursor = cursor;
                        m.logs.extend(lines);
                        m.logs.drain(..m.logs.len().saturating_sub(512));
                    }
                    Ok(None) => {
                        m.state = "Остановлен".into();
                        m.cursor = 0;
                    }
                    Err(e) => m.state = format!("IPC: {e:#}"),
                }
            }));
            ctx.request_repaint();
        });
    }
    fn sidebar(&mut self, ui: &mut Ui) {
        ui.heading(RichText::new("SorceryVoice").color(PURPLE).strong());
        ui.small("SERVER MANAGER");
        ui.add_space(12.);
        if primary(ui, "+  Новый сервер") {
            self.clear();
            self.page = Page::Setup;
            self.config = Config::default();
            if let Ok(path) = default_root() {
                self.folder = path
                    .with_file_name(format!("server-{}", self.profiles.len() + 1))
                    .display()
                    .to_string();
            }
        }
        ui.separator();
        ui.strong("Профили");
        egui::ScrollArea::vertical()
            .max_height(ui.available_height().max(200.) - 185.)
            .show(ui, |ui| {
                for root in self.profiles.clone() {
                    let selected =
                        self.root == root && !matches!(self.page, Page::Setup | Page::Template);
                    if ui
                        .selectable_label(
                            selected,
                            root.file_name().unwrap_or_default().to_string_lossy(),
                        )
                        .on_hover_text(root.display().to_string())
                        .clicked()
                    {
                        self.select(root);
                    }
                }
            });
        ui.separator();
        ui.label("Путь к профилю");
        ui.add(egui::TextEdit::singleline(&mut self.folder).desired_width(160.));
        if ui.button("Добавить папку").clicked() {
            let root = PathBuf::from(&self.folder);
            self.job(
                move |_| {
                    register(&root)?;
                    Ok((profiles()?, root.canonicalize()?))
                },
                |m, (list, root)| {
                    m.profiles = list;
                    m.select(root);
                },
            );
        }
        if ui.button("Импорт архива…").clicked() {
            self.page = Page::Import;
            self.folder.clear();
        }
    }
    fn fields(&mut self, ui: &mut Ui, init: bool) {
        let s = &mut self.config.settings;
        field(ui, "Название сервера", &mut s.name);
        ui.label("Приветствие");
        ui.add(
            egui::TextEdit::multiline(&mut s.welcome)
                .desired_rows(3)
                .desired_width(f32::INFINITY),
        );
        ui.horizontal(|ui| {
            ui.label("UDP");
            ui.add(egui::DragValue::new(&mut s.port).range(1..=65535));
            ui.label("Слоты");
            ui.add(egui::DragValue::new(&mut s.slots).range(8..=1024));
        });
        ui.label(if init {
            "Пароль (необязательно)"
        } else {
            "Новый пароль (пусто — сохранить текущий)"
        });
        ui.add_enabled(
            !self.remove,
            egui::TextEdit::singleline(&mut self.password).password(true),
        );
        if !init {
            ui.checkbox(&mut self.remove, "Снять пароль");
            ui.checkbox(&mut s.upnp, "UPnP при запуске");
        }
    }
    fn setup(&mut self, ui: &mut Ui) {
        match self.page {
            Page::Setup => {
                ui.heading("1 / 3    Параметры сервера");
                ui.separator();
                field(ui, "Новая или пустая папка", &mut self.folder);
                self.fields(ui, true);
                if primary(ui, "Выбрать каналы") {
                    if self.folder.trim().is_empty() || self.config.settings.name.trim().is_empty()
                    {
                        self.fail(anyhow::anyhow!("Укажите папку и название"));
                    } else {
                        self.message.clear();
                        self.page = Page::Template;
                    }
                }
            }
            Page::Template => {
                ui.heading("2 / 3    Структура каналов");
                ui.separator();
                for (p, name, preview) in PRESETS {
                    ui.radio_value(&mut self.preset, p, name);
                    ui.weak(preview);
                }
                ui.label("Opus 64 кбит/с  ·  Spacer для разделов  ·  TLS и SQLite автоматически");
                ui.checkbox(&mut self.config.settings.upnp, "Пробросить UDP через UPnP");
                ui.horizontal(|ui| {
                    if ui.button("Назад").clicked() {
                        self.page = Page::Setup;
                    }
                    if primary(ui, "Создать сервер") {
                        let (root, c, p, password) = (
                            PathBuf::from(&self.folder),
                            self.config.clone(),
                            self.preset,
                            self.password.clone(),
                        );
                        self.job(
                            move |_| {
                                let token = create(
                                    &root,
                                    c,
                                    p,
                                    (!password.is_empty()).then_some(password.as_str()),
                                )?;
                                Ok((root.canonicalize().unwrap_or(root), token))
                            },
                            |m, (root, key)| {
                                m.select(root.clone());
                                m.key = key;
                                m.page = Page::Ready;
                                if !m.profiles.contains(&root) {
                                    m.profiles.push(root);
                                }
                                m.discover();
                            },
                        );
                    }
                });
            }
            _ => {
                ui.heading("3 / 3    Сервер создан");
                ui.separator();
                ui.label("Первый одноразовый ключ ServerAdmin. Сохраните до выхода из мастера.");
                copy(ui, &self.key);
                self.addresses(ui);
                if primary(ui, "Запустить сервер") {
                    self.launch(false);
                }
                if ui.button("К панели управления").clicked() {
                    self.page = Page::Live;
                }
            }
        }
    }
    fn discover(&mut self) {
        self.job(
            |r| {
                let s = load_config(&r)?.settings;
                Ok((s.port, network::discover(s.port, s.upnp)))
            },
            |m, n| m.net = Some(n),
        );
    }
    fn addresses(&self, ui: &mut Ui) {
        if let Some((port, n)) = &self.net {
            ui.separator();
            let ip =
                |ip: Option<std::net::Ipv4Addr>| ip.map_or_else(|| "—".into(), |x| x.to_string());
            ui.label(format!(
                "LAN   {}     WAN   {}     UPnP   {}",
                ip(n.lan),
                ip(n.wan),
                if n.mapped { "активен" } else { "—" }
            ));
            if let Some(addr) = n.address(*port) {
                ui.label("Адрес для друзей");
                copy(ui, &addr);
            }
            for note in &n.notes {
                ui.weak(note);
            }
        }
    }
    fn launch(&mut self, reboot: bool) {
        self.job(
            move |r| {
                if reboot {
                    restart(&r)?
                } else {
                    start(&r)?
                }
                load_config(&r)
            },
            |m, config| {
                m.config = config;
                m.password.clear();
                m.remove = false;
                m.page = Page::Live;
                m.cursor = 0;
                m.logs.clear();
                if m.config.settings.upnp {
                    m.discover();
                }
            },
        );
    }
    fn live(&mut self, ui: &mut Ui) {
        let mut action = None;
        if let Some(s) = &self.stats {
            ui.horizontal_wrapped(|ui| {
                for (label, value) in [
                    (
                        "Онлайн",
                        format!("{}/{}", s.online.len(), self.config.settings.slots),
                    ),
                    (
                        "Uptime",
                        format!(
                            "{}:{:02}:{:02}",
                            s.uptime_s / 3600,
                            s.uptime_s / 60 % 60,
                            s.uptime_s % 60
                        ),
                    ),
                    ("RAM", format!("{:.1} МиБ", s.rss_bytes as f64 / 1048576.)),
                    ("CPU", format!("{:.1}%", s.cpu_millicores as f64 / 10.)),
                    ("RX / TX", format!("{} / {} Б", s.rx_bytes, s.tx_bytes)),
                ] {
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(" {label}  {value} "))
                                .background_color(PANEL)
                                .strong(),
                        )
                        .extend(),
                    );
                }
            });
            ui.separator();
            ui.strong("Участники");
            if s.online.is_empty() {
                ui.weak("Нет подключений");
            } else {
                field(ui, "Причина исключения или бана", &mut self.reason);
                egui::ScrollArea::vertical()
                    .id_salt("members")
                    .max_height(172.)
                    .show(ui, |ui| {
                        for member in &s.online {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(format!(
                                    "#{}  {}  /  канал {}",
                                    member.session, member.nick, member.channel
                                ));
                                if ui.button("Kick").clicked() {
                                    action =
                                        Some(Command::Kick(member.session, self.reason.clone()));
                                }
                                if ui.button("Ban UID").clicked() {
                                    action = Some(Command::Ban(Ban {
                                        target: BanTarget::User(member.uid),
                                        reason: self.reason.clone(),
                                        expires_unix_s: None,
                                    }));
                                }
                                if ui.button("Grant Server Admin").clicked() {
                                    action = Some(Command::GrantAdmin(member.uid));
                                }
                            });
                        }
                    });
            }
        }
        if let Some(cmd) = action {
            self.job(move |r| request(&r, cmd), |_, _| {});
        }
        ui.separator();
        ui.strong("Консоль");
        egui::Frame::new().fill(BG).inner_margin(10).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            egui::ScrollArea::vertical()
                .id_salt("logs")
                .max_height(300.)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    if self.logs.is_empty() {
                        ui.weak("Ожидание событий сервера");
                    }
                    for line in &self.logs {
                        ui.monospace(line);
                    }
                });
        });
    }
    fn archive(&mut self, ui: &mut Ui) {
        ui.heading("Резервная копия");
        ui.label("Архив содержит ключи TLS и IPC, базу, настройки и файлы каналов.");
        field(ui, "Файл .sorcerybak", &mut self.archive);
        if self.page == Page::Archive && ui.button("Экспорт выбранного профиля").clicked()
        {
            let path = PathBuf::from(&self.archive);
            self.job(move |r| backup::export(&r, &path), |_, _| {});
        }
        ui.separator();
        field(ui, "Новая папка для восстановления", &mut self.folder);
        if primary(ui, "Восстановить в новую папку") {
            let (path, root) = (PathBuf::from(&self.archive), PathBuf::from(&self.folder));
            self.job(
                move |_| {
                    backup::import(&path, &root)?;
                    register(&root)?;
                    Ok((profiles()?, root.canonicalize()?))
                },
                |m, (list, root)| {
                    m.profiles = list;
                    m.select(root);
                },
            );
        }
    }
    fn panel(&mut self, ui: &mut Ui) {
        if self.page == Page::Import {
            self.archive(ui);
            return;
        }
        if matches!(self.page, Page::Setup | Page::Template | Page::Ready) {
            self.setup(ui);
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.heading(&self.config.settings.name);
            let online = self.stats.is_some();
            ui.colored_label(if online { GREEN } else { Color32::GRAY }, &self.state);
            if ui
                .add_enabled(!online, egui::Button::new("Start"))
                .clicked()
            {
                self.launch(false);
            }
            if ui.add_enabled(online, egui::Button::new("Stop")).clicked() {
                self.job(|r| stop(&r), |m, _| m.stats = None);
            }
            if ui
                .add_enabled(online, egui::Button::new("Restart"))
                .clicked()
            {
                self.launch(true);
            }
        });
        ui.weak(self.root.display().to_string());
        ui.horizontal_wrapped(|ui| {
            for (p, label) in [
                (Page::Live, "Live"),
                (Page::Config, "Настройки"),
                (Page::Keys, "Ключи"),
                (Page::Network, "Сеть и запуск"),
                (Page::Archive, "Архив"),
            ] {
                if ui.selectable_label(self.page == p, label).clicked() {
                    self.page = p;
                    if p == Page::Keys {
                        self.job(
                            |r| {
                                let db = rusqlite::Connection::open_with_flags(
                                    r.join("server.db"),
                                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                                        | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
                                )?;
                                let bytes: Vec<u8> = db.query_row(
                                    "SELECT data FROM catalog WHERE id=1",
                                    [],
                                    |row| row.get(0),
                                )?;
                                let catalog: sorcery_server::Catalog =
                                    postcard::from_bytes(&bytes)?;
                                Ok(catalog
                                    .groups
                                    .into_iter()
                                    .map(|(id, g)| (id, g.name))
                                    .collect())
                            },
                            |m, groups| m.groups = groups,
                        );
                    }
                }
            }
        });
        ui.separator();
        match self.page {
            Page::Live => self.live(ui),
            Page::Config => {
                self.fields(ui, false);
                ui.label("Смена UDP-порта требует перезапуска.");
                if primary(ui, "Сохранить config.toml") {
                    let config = self.config.clone();
                    let change = if self.remove {
                        PasswordChange::Remove
                    } else if self.password.is_empty() {
                        PasswordChange::Keep
                    } else {
                        PasswordChange::Set(self.password.clone())
                    };
                    self.job(
                        move |r| {
                            configure(&r, config, change)?;
                            load_config(&r)
                        },
                        |m, c| {
                            m.config = c;
                            m.password.clear();
                            m.remove = false;
                            m.net = None;
                        },
                    );
                }
                if ui.button("Загрузить с диска").clicked() {
                    self.job(
                        |r| load_config(&r),
                        |m, c| {
                            m.config = c;
                            m.remove = false;
                            m.password.clear();
                        },
                    );
                }
                ui.separator();
                if ui.button("Убрать из списка (оставить файлы)").clicked()
                {
                    self.job(
                        |r| {
                            forget(&r)?;
                            profiles()
                        },
                        |m, list| {
                            m.profiles = list;
                            if let Some(r) = m.profiles.first() {
                                m.select(r.clone());
                            } else {
                                m.clear();
                                m.page = Page::Setup;
                                m.config = Config::default();
                            }
                        },
                    );
                }
            }
            Page::Keys => {
                ui.heading("Одноразовый ключ привилегий");
                for (id, name) in &self.groups {
                    ui.radio_value(&mut self.group, *id, format!("{name}  #{id}"));
                }
                ui.horizontal(|ui| {
                    ui.label("ID группы");
                    ui.add(egui::DragValue::new(&mut self.group).range(1..=u32::MAX));
                });
                if primary(ui, "Выпустить ключ") {
                    let id = self.group;
                    self.job(move |r| issue(&r, id), |m, key| m.key = key);
                }
                if !self.key.is_empty() {
                    ui.label("Последний выданный ключ");
                    copy(ui, &self.key);
                }
            }
            Page::Network => {
                if primary(ui, "Проверить адреса и применить UPnP") {
                    self.discover();
                }
                if ui.button("Удалить проброс").clicked() {
                    self.job(
                        |r| network::unmap(load_config(&r)?.settings.port),
                        |m, _| m.net = None,
                    );
                }
                self.addresses(ui);
                ui.separator();
                ui.heading("Автозапуск");
                ui.horizontal_wrapped(|ui| {
                    for (label, op) in [
                        (
                            "Показать",
                            system::unit as fn(&std::path::Path) -> Result<String>,
                        ),
                        ("Установить", system::install),
                        ("Удалить", system::uninstall),
                    ] {
                        if ui.button(label).clicked() {
                            self.job(move |r| op(&r), |m, s| m.message = s);
                        }
                    }
                });
                if ui
                    .button(if cfg!(windows) {
                        "Добавить правило UDP (netsh)"
                    } else {
                        "Команды ufw и firewalld"
                    })
                    .clicked()
                {
                    self.job(
                        |r| system::firewall(load_config(&r)?.settings.port),
                        |m, s| m.message = s,
                    );
                }
            }
            _ => self.archive(ui),
        }
    }
}
impl eframe::App for Manager {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.show(ctx);
    }
}
impl Manager {
    fn show(&mut self, ctx: &egui::Context) {
        self.poll(ctx);
        egui::SidePanel::left("servers")
            .default_width(190.)
            .width_range(175.0..=270.0)
            .show(ctx, |ui| {
                ui.add_enabled_ui(!self.busy, |ui| self.sidebar(ui));
            });
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BG).inner_margin(18))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    if self.busy {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Выполняется операция…");
                        });
                    } else if !self.message.is_empty() {
                        ui.colored_label(
                            if self.error {
                                Color32::LIGHT_RED
                            } else {
                                GREEN
                            },
                            &self.message,
                        );
                        if self.message.contains('\n') && ui.button("Копировать вывод").clicked()
                        {
                            ctx.copy_text(self.message.clone());
                        }
                    }
                    ui.add_enabled_ui(!self.busy, |ui| self.panel(ui));
                });
            });
        if self.busy {
            ctx.request_repaint_after(Duration::from_millis(75));
        }
    }
}
