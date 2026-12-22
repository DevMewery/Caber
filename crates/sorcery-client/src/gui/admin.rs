use eframe::egui::{self, ComboBox, DragValue, Ui};
use sorcery_client::session::State;
use sorcery_proto::{
    identity::Uid,
    packets::{
        Ban, BanTarget, Channel, ClientPacket, Group, Lifetime, PasswordChange, Profile, Scope,
    },
    permissions::{Permission, Permissions},
};
use std::{
    collections::BTreeMap,
    time::{SystemTime, UNIX_EPOCH},
};

const LOBBY: u32 = 1;
const GUEST: u32 = 1;
const ADMIN: u32 = 2;

pub(super) enum Admin {
    Channel(Box<ChannelForm>),
    Groups(Option<Box<GroupForm>>),
    Bans(Box<BanForm>),
}

impl Admin {
    pub(super) fn channel(s: &State, id: Option<u32>, parent: Option<u32>) -> Self {
        let original = id.and_then(|id| s.channels.get(&id)).cloned();
        let channel = original.clone().unwrap_or_else(|| Channel {
            id: id.unwrap_or_else(|| next_id(&s.channels)),
            parent,
            order: 0,
            name: String::new(),
            topic: String::new(),
            lifetime: parent
                .and_then(|p| s.channels.get(&p))
                .map_or(Lifetime::Permanent, |c| c.lifetime.clone()),
            locked: false,
            slots: None,
            profile: Profile::Voice,
            bitrate_kbps: 64,
            thresholds: Permissions::default(),
        });
        Self::Channel(Box::new(ChannelForm {
            channel,
            original,
            create: id.is_none(),
            password: PasswordChange::Keep,
            deleting: false,
        }))
    }

    pub(super) fn groups() -> Self {
        Self::Groups(None)
    }

    pub(super) fn bans() -> Self {
        Self::Bans(Box::default())
    }

    pub(super) fn show(
        &mut self,
        ctx: &egui::Context,
        s: &State,
        send: &mut dyn FnMut(ClientPacket),
    ) -> bool {
        let title = match self {
            Self::Channel(f) if f.create => "Новый канал",
            Self::Channel(_) => "Настройки канала",
            Self::Groups(_) => "Группы и права",
            Self::Bans(_) => "Блокировки",
        };
        let mut open = true;
        let mut close = false;
        egui::Window::new(title)
            .open(&mut open)
            .collapsible(false)
            .default_width(544.0)
            .vscroll(true)
            .show(ctx, |ui| match self {
                Self::Channel(f) => close = f.show(ui, s, send),
                Self::Groups(editor) => {
                    if let Some(f) = editor {
                        if f.show(ui, s, send) {
                            *editor = None;
                        }
                    } else {
                        if super::primary(ui, "Создать группу") {
                            *editor = Some(Box::new(GroupForm::new(s, None)));
                        }
                        for g in s.groups.values() {
                            ui.separator();
                            ui.horizontal_wrapped(|ui| {
                                if ui
                                    .button(if g.id == ADMIN {
                                        "Просмотр"
                                    } else {
                                        "Изменить"
                                    })
                                    .clicked()
                                {
                                    *editor = Some(Box::new(GroupForm::new(s, Some(g))));
                                }
                                ui.strong(format!("{} · №{}", g.name, g.id));
                                ui.weak(scope_name(s, &g.scope));
                            });
                        }
                    }
                }
                Self::Bans(f) => f.show(ui, s, send),
            });
        open && !close
    }
}

fn next_id<T>(items: &BTreeMap<u32, T>) -> u32 {
    let mut id = items
        .keys()
        .next_back()
        .copied()
        .unwrap_or(2)
        .saturating_add(1)
        .max(3);
    if items.contains_key(&id) {
        id = 3;
        while items.contains_key(&id) {
            id += 1;
        }
    }
    id
}

fn error(ui: &mut Ui, message: &str) {
    ui.colored_label(ui.visuals().error_fg_color, message);
}

fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= 128 && !name.chars().any(char::is_control)
}

fn channel_name(s: &State, id: u32) -> String {
    s.channels.get(&id).map_or_else(
        || format!("Нет канала №{id}"),
        |c| format!("{} · №{id}", c.name),
    )
}

fn scope_name(s: &State, scope: &Scope) -> String {
    match scope {
        Scope::Server => "Весь сервер".into(),
        Scope::Channel(id) => channel_name(s, *id),
    }
}

fn confirm(ui: &mut Ui, asking: &mut bool, question: &str, action: &str) -> bool {
    if !*asking {
        *asking = ui.button(action).clicked();
        return false;
    }
    error(ui, question);
    ui.horizontal(|ui| {
        if ui.button("Нет").clicked() {
            *asking = false;
        }
        ui.button(format!("Да, {}", action.to_lowercase()))
            .clicked()
    })
    .inner
}

fn permissions(ui: &mut Ui, rights: &mut Permissions, group: bool, lobby: bool) {
    use Permission::*;
    super::section(ui, "Права доступа");
    ui.label(if group {
        "Галочка выдаёт право даже при силе 0. Защита задаёт минимальную силу для действий над участником."
    } else {
        "Порог — минимальная сила права для действия в канале. При нуле само право всё равно требуется."
    });
    ui.add_space(4.);
    egui::Grid::new("permissions")
        .spacing([16., 4.])
        .striped(true)
        .show(ui, |ui| {
            ui.strong("Действие");
            if group {
                ui.strong("Выдать");
                ui.strong("Сила");
            }
            ui.strong(if group { "Защита" } else { "Порог" });
            ui.end_row();
            for (key, label) in [
                (Join, "Вход"),
                (Subscribe, "Подписка"),
                (Talk, "Разговор"),
                (GrantTalkPower, "Выдача слова"),
                (Move, "Перемещение"),
                (KickChannel, "Исключение из канала"),
                (KickServer, "Исключение с сервера"),
                (Ban, "Блокировка"),
                (Poke, "Сигнал участнику"),
                (FileUpload, "Загрузка на сервер"),
                (FileDownload, "Скачивание"),
                (ChannelModify, "Изменение каналов"),
                (PermissionsModify, "Управление правами"),
            ] {
                ui.label(label);
                if group {
                    let mut granted = rights.power(key).is_some();
                    let mut power = rights.power(key).unwrap_or_default();
                    ui.checkbox(&mut granted, "");
                    ui.add_enabled(granted, DragValue::new(&mut power));
                    if granted {
                        rights.grant(key, power);
                    } else {
                        rights.revoke(key);
                    }
                }
                let mut needed = rights.needed_power(key);
                if ui
                    .add_enabled(!(lobby && key == Join), DragValue::new(&mut needed))
                    .changed()
                {
                    rights.set_needed_power(key, needed);
                }
                ui.end_row();
            }
        });
}

pub(super) struct ChannelForm {
    channel: Channel,
    original: Option<Channel>,
    create: bool,
    password: PasswordChange,
    deleting: bool,
}

fn valid_parent(s: &State, id: u32, mut parent: Option<u32>) -> bool {
    for _ in 0..=s.channels.len() {
        let Some(p) = parent else { return true };
        let Some(c) = s.channels.get(&p) else {
            return false;
        };
        if p == id {
            return false;
        }
        parent = c.parent;
    }
    false
}

impl ChannelForm {
    fn show(&mut self, ui: &mut Ui, s: &State, send: &mut dyn FnMut(ClientPacket)) -> bool {
        let c = &mut self.channel;
        if (!self.create && self.original.is_none())
            || self.original.as_ref() != s.channels.get(&c.id)
        {
            error(ui, "Список каналов изменился. Откройте настройки заново.");
            return ui.button("Закрыть").clicked();
        }
        let lobby = c.id == LOBBY;
        let children = s.channels.values().any(|child| child.parent == Some(c.id));
        let occupied = s.members.values().any(|m| m.channel == c.id);
        ui.label("Название");
        ui.text_edit_singleline(&mut c.name);
        ui.label("Тема");
        ui.add(egui::TextEdit::multiline(&mut c.topic).desired_rows(2));
        ui.horizontal_wrapped(|ui| {
            ui.label("Родитель");
            ui.add_enabled_ui(!lobby, |ui| {
                ComboBox::from_id_salt("parent")
                    .selected_text(
                        c.parent
                            .map_or_else(|| "Верхний уровень".into(), |id| channel_name(s, id)),
                    )
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut c.parent, None, "Верхний уровень");
                        for &id in s.channels.keys() {
                            if valid_parent(s, c.id, Some(id)) {
                                ui.selectable_value(&mut c.parent, Some(id), channel_name(s, id));
                            }
                        }
                    });
            });
            ui.label("Порядок");
            ui.add(DragValue::new(&mut c.order));
        });
        ui.add_enabled_ui(!lobby && !children, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.radio_value(&mut c.lifetime, Lifetime::Permanent, "Постоянный");
                ui.radio_value(&mut c.lifetime, Lifetime::SemiPermanent, "До перезапуска");
                ui.radio_value(&mut c.lifetime, Lifetime::Temporary, "Пока есть участники");
            });
        });
        if children {
            ui.small("У канала с подканалами нельзя изменить срок действия.");
        }
        ui.horizontal_wrapped(|ui| {
            ui.radio_value(&mut c.profile, Profile::Voice, "Речь");
            ui.radio_value(&mut c.profile, Profile::Music, "Музыка");
            ui.add(
                DragValue::new(&mut c.bitrate_kbps)
                    .range(8..=510)
                    .suffix(" кбит/с"),
            );
        });
        if !lobby {
            ui.horizontal(|ui| {
                let mut limited = c.slots.is_some();
                if ui.checkbox(&mut limited, "Ограничить число мест").changed() {
                    c.slots = limited.then_some(10);
                }
                if let Some(slots) = &mut c.slots {
                    ui.add(DragValue::new(slots).range(1..=1024));
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.label("Пароль");
                ui.radio_value(
                    &mut self.password,
                    PasswordChange::Keep,
                    if c.locked {
                        "Сохранить текущий"
                    } else {
                        "Без пароля"
                    },
                );
                if c.locked {
                    ui.radio_value(&mut self.password, PasswordChange::Remove, "Убрать");
                }
                if ui
                    .radio(
                        matches!(self.password, PasswordChange::Set(_)),
                        "Задать новый",
                    )
                    .clicked()
                {
                    self.password = PasswordChange::Set(String::new());
                }
            });
            if let PasswordChange::Set(p) = &mut self.password {
                ui.add(egui::TextEdit::singleline(p).password(true));
            }
        }
        ui.collapsing("Пороги прав", |ui| {
            permissions(ui, &mut c.thresholds, false, lobby)
        });
        let parent = c.parent.and_then(|id| s.channels.get(&id));
        let spacer = ["[spacer", "[cspacer", "[lspacer", "[rspacer", "[*spacer"]
            .iter()
            .any(|tag| c.name.starts_with(tag));
        let problem = if !valid_name(&c.name) {
            Some("Введите название без управляющих символов, до 128 байт.")
        } else if c.topic.len() > 4096 {
            Some("Тема длиннее 4096 байт.")
        } else if matches!(&self.password,PasswordChange::Set(p) if p.is_empty() || p.len()>256) {
            Some("Введите пароль длиной от 1 до 256 байт.")
        } else if !valid_parent(s, c.id, c.parent) {
            Some("Выберите существующий родительский канал без циклов.")
        } else if parent.is_some_and(|p| match p.lifetime {
            Lifetime::Permanent => false,
            Lifetime::SemiPermanent => c.lifetime == Lifetime::Permanent,
            Lifetime::Temporary => c.lifetime != Lifetime::Temporary,
        }) {
            Some("Подканал не может существовать дольше родителя.")
        } else if spacer && (lobby || occupied || c.lifetime == Lifetime::Temporary) {
            Some("Разделитель не может быть входным, занятым или временным каналом.")
        } else {
            None
        };
        if let Some(msg) = problem {
            error(ui, msg);
        }
        ui.separator();
        if ui
            .horizontal(|ui| {
                if ui
                    .add_enabled(
                        problem.is_none() && !self.deleting,
                        egui::Button::new(if self.create {
                            "Создать"
                        } else {
                            "Сохранить"
                        }),
                    )
                    .clicked()
                {
                    send(ClientPacket::SaveChannel {
                        create: self.create,
                        channel: c.clone(),
                        password: self.password.clone(),
                    });
                    return true;
                }
                ui.button("Отмена").clicked()
            })
            .inner
        {
            return true;
        }
        if !self.create && !lobby {
            if children || occupied {
                self.deleting = false;
                ui.small("Для удаления освободите канал и переместите его подканалы.");
            } else if confirm(
                ui,
                &mut self.deleting,
                "Удалить канал вместе с его файлами и группами?",
                "Удалить канал",
            ) {
                send(ClientPacket::DeleteChannel(c.id));
                return true;
            }
        }
        false
    }
}

pub(super) struct GroupForm {
    group: Group,
    original: Option<Group>,
    deleting: bool,
    preview: Option<egui::TextureHandle>,
    icon_error: Option<String>,
}

fn read_icon(path: &std::path::Path) -> Result<Vec<u8>, String> {
    let mut reader =
        image::ImageReader::open(path).map_err(|e| format!("Не удалось открыть файл: {e}"))?;
    reader.set_format(image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let image = reader
        .decode()
        .map_err(|e| format!("Нужен PNG до 4096 × 4096: {e}"))?;
    Ok(image
        .resize_exact(16, 16, image::imageops::FilterType::Lanczos3)
        .into_rgba8()
        .into_raw())
}

impl GroupForm {
    fn new(s: &State, original: Option<&Group>) -> Self {
        // SaveGroup is an upsert in v1. Independent editors must not all
        // propose max_id + 1 when working from the same server snapshot.
        use std::hash::{BuildHasher, RandomState};
        let seed = RandomState::new();
        Self {
            group: original.cloned().unwrap_or_else(|| Group {
                id: (0_u32..)
                    .map(|n| seed.hash_one(n) as u32)
                    .find(|id| *id > ADMIN && !s.groups.contains_key(id))
                    .unwrap_or_else(|| next_id(&s.groups)),
                name: String::new(),
                scope: Scope::Server,
                permissions: Permissions::default(),
                icon: None,
            }),
            original: original.cloned(),
            deleting: false,
            preview: None,
            icon_error: None,
        }
    }

    fn icon(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label("Значок 16 × 16");
            if let Some(bytes) = self.group.icon.as_ref().filter(|v| v.len() == 1024) {
                let texture = self.preview.get_or_insert_with(|| {
                    ui.ctx().load_texture(
                        "group-icon",
                        egui::ColorImage::from_rgba_unmultiplied([16, 16], bytes),
                        egui::TextureOptions::NEAREST,
                    )
                });
                ui.image((texture.id(), egui::vec2(32., 32.)));
                if ui.button("Убрать значок").clicked() {
                    self.group.icon = None;
                    self.preview = None;
                    self.icon_error = None;
                }
            }
            if ui.button("Выбрать PNG…").clicked() {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("PNG", &["png"])
                    .pick_file()
                {
                    match read_icon(&path) {
                        Ok(bytes) => {
                            self.group.icon = Some(bytes);
                            self.preview = None;
                            self.icon_error = None;
                        }
                        Err(msg) => self.icon_error = Some(msg),
                    }
                }
            }
        });
        if let Some(msg) = &self.icon_error {
            error(ui, msg);
        }
    }

    fn show(&mut self, ui: &mut Ui, s: &State, send: &mut dyn FnMut(ClientPacket)) -> bool {
        let id = self.group.id;
        let create = self.original.is_none();
        if self.original.as_ref() != s.groups.get(&id) {
            error(ui, "Группа изменилась на сервере. Откройте её заново.");
            return ui.button("К списку").clicked();
        }
        ui.add_enabled_ui(id != ADMIN, |ui| {
            ui.label("Название группы");
            ui.text_edit_singleline(&mut self.group.name);
            ui.add_enabled_ui(create, |ui| {
                ComboBox::from_label("Область действия")
                    .selected_text(scope_name(s, &self.group.scope))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.group.scope, Scope::Server, "Весь сервер");
                        for &room in s.channels.keys() {
                            ui.selectable_value(
                                &mut self.group.scope,
                                Scope::Channel(room),
                                channel_name(s, room),
                            );
                        }
                    });
            });
            self.icon(ui);
            permissions(ui, &mut self.group.permissions, true, false);
        });
        if !create && id != GUEST {
            ui.collapsing(
                "Участники в сети · изменения применяются сразу",
                |ui| {
                    for member in s.members.values() {
                        let mut enabled = member.groups.contains(&id);
                        if ui
                            .checkbox(
                                &mut enabled,
                                format!("{} · №{}", member.nick, member.session),
                            )
                            .on_hover_text(member.uid.to_string())
                            .changed()
                        {
                            send(ClientPacket::SetMembership {
                                uid: member.uid,
                                group: id,
                                enabled,
                            });
                        }
                    }
                },
            );
        }
        let problem = if !valid_name(&self.group.name) {
            Some("Введите название без управляющих символов, до 128 байт.")
        } else if id == GUEST && self.group.permissions.power(Permission::Join).is_none() {
            Some("Гостям необходимо право входа.")
        } else if matches!(self.group.scope,Scope::Channel(c) if !s.channels.contains_key(&c)) {
            Some("Указанный канал удалён.")
        } else {
            None
        };
        if let Some(msg) = problem {
            error(ui, msg);
        }
        ui.separator();
        if ui
            .horizontal_wrapped(|ui| {
                if id != ADMIN
                    && ui
                        .add_enabled(
                            problem.is_none() && !self.deleting,
                            egui::Button::new(if create {
                                "Создать"
                            } else {
                                "Сохранить"
                            }),
                        )
                        .clicked()
                {
                    send(ClientPacket::SaveGroup(self.group.clone()));
                    return true;
                }
                ui.button("К списку без сохранения").clicked()
            })
            .inner
        {
            return true;
        }
        if !create
            && id != ADMIN
            && id != GUEST
            && confirm(
                ui,
                &mut self.deleting,
                "Удалить группу у всех участников?",
                "Удалить группу",
            )
        {
            send(ClientPacket::DeleteGroup(id));
            return true;
        }
        false
    }
}

#[derive(Default)]
pub(super) struct BanForm {
    uid: String,
    ip: String,
    reason: String,
    minutes: u32,
    editing: Option<(u64, Ban)>,
    replacement: Option<(u64, Ban)>,
    removing: Option<(u64, Ban)>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl BanForm {
    fn edit(id: u64, ban: &Ban) -> Self {
        let mut form = Self {
            editing: Some((id, ban.clone())),
            reason: ban.reason.clone(),
            minutes: ban.expires_unix_s.map_or(0, |t| {
                t.saturating_sub(now())
                    .div_ceil(60)
                    .clamp(1, u32::MAX as u64) as u32
            }),
            ..Self::default()
        };
        match ban.target {
            BanTarget::User(u) => form.uid = u.to_string(),
            BanTarget::Ip(ip) => form.ip = ip.to_string(),
            BanTarget::Both(u, ip) => {
                form.uid = u.to_string();
                form.ip = ip.to_string();
            }
        }
        form
    }

    fn build(&self) -> Result<Ban, &'static str> {
        let uid = (!self.uid.trim().is_empty())
            .then(|| {
                blake3::Hash::from_hex(self.uid.trim())
                    .map(|h| Uid(*h.as_bytes()))
                    .map_err(|_| "UID должен состоять из 64 шестнадцатеричных цифр.")
            })
            .transpose()?;
        let ip = (!self.ip.trim().is_empty())
            .then(|| {
                self.ip
                    .trim()
                    .parse()
                    .map_err(|_| "Введите IPv4 или IPv6 без порта.")
            })
            .transpose()?;
        let target = match (uid, ip) {
            (Some(u), Some(ip)) => BanTarget::Both(u, ip),
            (Some(u), None) => BanTarget::User(u),
            (None, Some(ip)) => BanTarget::Ip(ip),
            (None, None) => return Err("Укажите UID или IP-адрес."),
        };
        if self.reason.len() > 512 {
            return Err("Причина длиннее 512 байт.");
        }
        Ok(Ban {
            target,
            reason: self.reason.clone(),
            expires_unix_s: (self.minutes > 0).then(|| now() + u64::from(self.minutes) * 60),
        })
    }

    fn show(&mut self, ui: &mut Ui, s: &State, send: &mut dyn FnMut(ClientPacket)) {
        let top = ui.next_widget_position();
        if let Some((id, old)) = &self.editing {
            ui.strong(format!("Замена блокировки №{id}"));
            ui.small("Сначала создайте новую запись, затем подтвердите снятие прежней.");
            if let Some((previous_max, new)) = &self.replacement {
                if s.bans.get(id) == Some(old)
                    && s.bans.iter().any(|(n, b)| {
                        n > previous_max && b == new && b.expires_unix_s.is_none_or(|t| t > now())
                    })
                {
                    if ui
                        .button(format!("Снять прежнюю блокировку №{id}"))
                        .clicked()
                    {
                        send(ClientPacket::Unban(*id));
                        send(ClientPacket::ListBans);
                        *self = Self::default();
                        return;
                    }
                } else {
                    ui.label("Обе записи пока не подтверждены. Обновите список и проверьте ответ сервера.");
                }
            }
        } else {
            ui.strong("Новая блокировка");
        }
        if self.replacement.is_none() {
            ComboBox::from_id_salt("member")
                .selected_text("Выбрать UID участника")
                .show_ui(ui, |ui| {
                    for m in s.members.values().filter(|m| m.session != s.session) {
                        ui.selectable_value(
                            &mut self.uid,
                            m.uid.to_string(),
                            format!("{} · №{}", m.nick, m.session),
                        );
                    }
                });
            ui.add(
                egui::TextEdit::singleline(&mut self.uid)
                    .hint_text("UID")
                    .desired_width(f32::INFINITY),
            );
            ui.add(egui::TextEdit::singleline(&mut self.ip).hint_text("IP-адрес"));
            ui.small("Если заполнены оба поля, достаточно совпадения UID или IP.");
            ui.add(egui::TextEdit::singleline(&mut self.reason).hint_text("Причина"));
            ui.horizontal_wrapped(|ui| {
                ui.label("Срок с текущего момента");
                ui.add(DragValue::new(&mut self.minutes).suffix(" мин"));
                ui.label("0 — бессрочно");
            });
            match self.build() {
                Err(msg) => error(ui, msg),
                Ok(ban) => {
                    if ui.button("Создать блокировку").clicked() {
                        send(ClientPacket::Ban(ban.clone()));
                        send(ClientPacket::ListBans);
                        if self.editing.is_some() {
                            self.replacement =
                                Some((s.bans.keys().next_back().copied().unwrap_or_default(), ban));
                        } else {
                            *self = Self::default();
                        }
                        return;
                    }
                }
            }
        }
        if self.editing.is_some() && ui.button("Завершить без снятия прежней").clicked()
        {
            *self = Self::default();
        }
        ui.separator();
        ui.horizontal(|ui| {
            ui.strong("Активные блокировки");
            if ui.button("Обновить").clicked() {
                self.removing = None;
                send(ClientPacket::ListBans);
            }
        });
        let time = now();
        for (&id, b) in s
            .bans
            .iter()
            .rev()
            .filter(|(_, b)| b.expires_unix_s.is_none_or(|t| t > time))
        {
            ui.separator();
            let duration = b.expires_unix_s.map_or_else(
                || "бессрочно".into(),
                |t| format!("осталось {} мин.", (t - time).div_ceil(60)),
            );
            ui.strong(format!("№{id} · {duration}"));
            if let BanTarget::User(u) | BanTarget::Both(u, _) = b.target {
                ui.label(format!("UID: {u}"));
            }
            if let BanTarget::Ip(ip) | BanTarget::Both(_, ip) = b.target {
                ui.label(format!("IP: {ip}"));
            }
            if !b.reason.is_empty() {
                ui.label(&b.reason);
            }
            if self.editing.is_none() {
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Изменить").clicked() {
                        *self = Self::edit(id, b);
                        ui.scroll_to_rect(egui::Rect::from_pos(top), Some(egui::Align::TOP));
                    }
                    if self
                        .removing
                        .as_ref()
                        .is_some_and(|(n, old)| *n == id && old == b)
                    {
                        if ui.button("Подтвердить снятие").clicked() {
                            send(ClientPacket::Unban(id));
                            send(ClientPacket::ListBans);
                            self.removing = None;
                        }
                        if ui.button("Отмена").clicked() {
                            self.removing = None;
                        }
                    } else if ui.button("Снять").clicked() {
                        self.removing = Some((id, b.clone()));
                    }
                });
            }
        }
    }
}
