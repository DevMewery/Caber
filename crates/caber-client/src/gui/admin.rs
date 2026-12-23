use caber_client::{profile::Protocol, session::State};
use caber_proto::{
    identity::Uid,
    packets::{
        Ban, BanTarget, Channel, ClientPacket, Group, Lifetime, PasswordChange, Profile, Scope,
    },
    permissions::{Permission, Permissions},
};
use eframe::egui::{self, ComboBox, DragValue, Ui};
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
            Self::Channel(f) if f.create => "New Channel",
            Self::Channel(_) => "Channel Settings",
            Self::Groups(_) => "Groups & Permissions",
            Self::Bans(_) => "Bans",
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
                        if super::primary(ui, "Create Group") {
                            *editor = Some(Box::new(GroupForm::new(s, None)));
                        }
                        for g in s.groups.values() {
                            ui.separator();
                            ui.horizontal_wrapped(|ui| {
                                if ui
                                    .button(if s.protocol == Protocol::Caber && g.id == ADMIN {
                                        "View"
                                    } else {
                                        "Edit"
                                    })
                                    .clicked()
                                {
                                    *editor = Some(Box::new(GroupForm::new(s, Some(g))));
                                }
                                ui.strong(format!("{} · #{}", g.name, g.id));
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
        || format!("Missing channel #{id}"),
        |c| format!("{} · #{id}", c.name),
    )
}

fn scope_name(s: &State, scope: &Scope) -> String {
    match scope {
        Scope::Server => "Entire server".into(),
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
        if ui.button("No").clicked() {
            *asking = false;
        }
        ui.button(format!("Yes, {}", action.to_lowercase()))
            .clicked()
    })
    .inner
}

fn permissions(ui: &mut Ui, rights: &mut Permissions, group: bool, lobby: bool) {
    use Permission::*;
    super::section(ui, "Permissions");
    ui.label(if group {
        "Checking the box grants the permission even at power 0. Guard sets the minimum power required to act on a member."
    } else {
        "Threshold is the minimum permission power required in this channel. At 0, the permission itself is still required."
    });
    ui.add_space(4.);
    egui::Grid::new("permissions")
        .spacing([16., 4.])
        .striped(true)
        .show(ui, |ui| {
            ui.strong("Action");
            if group {
                ui.strong("Grant");
                ui.strong("Power");
            }
            ui.strong(if group { "Guard" } else { "Threshold" });
            ui.end_row();
            for (key, label) in [
                (Join, "Join"),
                (Subscribe, "Subscribe"),
                (Talk, "Talk"),
                (GrantTalkPower, "Grant talk power"),
                (Move, "Move"),
                (KickChannel, "Kick from channel"),
                (KickServer, "Kick from server"),
                (Ban, "Ban"),
                (Poke, "Poke member"),
                (FileUpload, "Upload files"),
                (FileDownload, "Download files"),
                (ChannelModify, "Modify channels"),
                (PermissionsModify, "Manage permissions"),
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
            error(ui, "Channel list changed. Reopen settings.");
            return ui.button("Close").clicked();
        }
        let ts3 = s.protocol == Protocol::TeamSpeak;
        let lobby = !ts3 && c.id == LOBBY;
        let children = s.channels.values().any(|child| child.parent == Some(c.id));
        let occupied = s.members.values().any(|m| m.channel == c.id);
        ui.label("Name");
        ui.text_edit_singleline(&mut c.name);
        ui.label("Topic");
        ui.add(egui::TextEdit::multiline(&mut c.topic).desired_rows(2));
        ui.horizontal_wrapped(|ui| {
            ui.label("Parent");
            ui.add_enabled_ui(!lobby, |ui| {
                ComboBox::from_id_salt("parent")
                    .selected_text(
                        c.parent
                            .map_or_else(|| "Top level".into(), |id| channel_name(s, id)),
                    )
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut c.parent, None, "Top level");
                        for &id in s.channels.keys() {
                            if valid_parent(s, c.id, Some(id)) {
                                ui.selectable_value(&mut c.parent, Some(id), channel_name(s, id));
                            }
                        }
                    });
            });
            ui.label("Order");
            ui.add(DragValue::new(&mut c.order));
        });
        ui.add_enabled_ui(!lobby && !children, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.radio_value(&mut c.lifetime, Lifetime::Permanent, "Permanent");
                ui.radio_value(&mut c.lifetime, Lifetime::SemiPermanent, "Semi-permanent");
                ui.radio_value(&mut c.lifetime, Lifetime::Temporary, "Temporary");
            });
        });
        if children {
            ui.small("Cannot change lifetime of a channel with subchannels.");
        }
        ui.horizontal_wrapped(|ui| {
            ui.radio_value(&mut c.profile, Profile::Voice, "Voice");
            ui.radio_value(&mut c.profile, Profile::Music, "Music");
            if ts3 {
                let mut quality = (c.bitrate_kbps.saturating_sub(16) / 8).min(10);
                if ui
                    .add(egui::Slider::new(&mut quality, 0..=10).text("Quality"))
                    .changed()
                {
                    c.bitrate_kbps = 16 + quality * 8;
                }
            } else {
                ui.add(
                    DragValue::new(&mut c.bitrate_kbps)
                        .range(8..=510)
                        .suffix(" kbps"),
                );
            }
        });
        if !lobby {
            ui.horizontal(|ui| {
                let mut limited = c.slots.is_some();
                if ui.checkbox(&mut limited, "Limit slots").changed() {
                    c.slots = limited.then_some(10);
                }
                if let Some(slots) = &mut c.slots {
                    ui.add(DragValue::new(slots).range(1..=1024));
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.label("Password");
                ui.radio_value(
                    &mut self.password,
                    PasswordChange::Keep,
                    if c.locked {
                        "Keep current"
                    } else {
                        "No password"
                    },
                );
                if c.locked {
                    ui.radio_value(&mut self.password, PasswordChange::Remove, "Remove");
                }
                if ui
                    .radio(matches!(self.password, PasswordChange::Set(_)), "Set new")
                    .clicked()
                {
                    self.password = PasswordChange::Set(String::new());
                }
            });
            if let PasswordChange::Set(p) = &mut self.password {
                ui.add(egui::TextEdit::singleline(p).password(true));
            }
        }
        if !ts3 {
            ui.collapsing("Permission Thresholds", |ui| {
                permissions(ui, &mut c.thresholds, false, lobby)
            });
        }
        let parent = c.parent.and_then(|id| s.channels.get(&id));
        let spacer = ["[spacer", "[cspacer", "[lspacer", "[rspacer", "[*spacer"]
            .iter()
            .any(|tag| c.name.starts_with(tag));
        let problem = if !valid_name(&c.name) {
            Some("Enter a name without control characters, up to 128 bytes.")
        } else if c.topic.len() > 4096 {
            Some("Topic exceeds 4096 bytes.")
        } else if matches!(&self.password,PasswordChange::Set(p) if p.is_empty() || p.len()>256) {
            Some("Enter a password between 1 and 256 bytes.")
        } else if !valid_parent(s, c.id, c.parent) {
            Some("Choose an existing parent channel without cycles.")
        } else if parent.is_some_and(|p| match p.lifetime {
            Lifetime::Permanent => false,
            Lifetime::SemiPermanent => c.lifetime == Lifetime::Permanent,
            Lifetime::Temporary => c.lifetime != Lifetime::Temporary,
        }) {
            Some("A subchannel cannot outlive its parent.")
        } else if spacer && (lobby || occupied || c.lifetime == Lifetime::Temporary) {
            Some("A spacer cannot be the lobby, occupied, or temporary.")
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
                        egui::Button::new(if self.create { "Create" } else { "Save" }),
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
                ui.button("Cancel").clicked()
            })
            .inner
        {
            return true;
        }
        if !self.create && !lobby {
            if children || occupied {
                self.deleting = false;
                ui.small("Empty the channel and move its subchannels before deleting.");
            } else if confirm(
                ui,
                &mut self.deleting,
                "Delete channel along with its files and groups?",
                "Delete channel",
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
        image::ImageReader::open(path).map_err(|e| format!("Failed to open file: {e}"))?;
    reader.set_format(image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let image = reader
        .decode()
        .map_err(|e| format!("Expected a PNG up to 4096 × 4096: {e}"))?;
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
            ui.label("Icon 16 × 16");
            if let Some(bytes) = self.group.icon.as_ref().filter(|v| v.len() == 1024) {
                let texture = self.preview.get_or_insert_with(|| {
                    ui.ctx().load_texture(
                        "group-icon",
                        egui::ColorImage::from_rgba_unmultiplied([16, 16], bytes),
                        egui::TextureOptions::NEAREST,
                    )
                });
                ui.image((texture.id(), egui::vec2(32., 32.)));
                if ui.button("Remove icon").clicked() {
                    self.group.icon = None;
                    self.preview = None;
                    self.icon_error = None;
                }
            }
            if ui.button("Choose PNG…").clicked() {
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
        let ts3 = s.protocol == Protocol::TeamSpeak;
        let admin = !ts3 && id == ADMIN;
        let guest = !ts3 && id == GUEST;
        if self.original.as_ref() != s.groups.get(&id) {
            error(ui, "Group changed on the server. Reopen it.");
            return ui.button("Back to list").clicked();
        }
        ui.add_enabled_ui(!admin, |ui| {
            ui.label("Group name");
            ui.text_edit_singleline(&mut self.group.name);
            if ts3 {
                ui.small("Server group. Manage permissions and icons in TeamSpeak.");
                return;
            }
            ui.add_enabled_ui(create, |ui| {
                ComboBox::from_label("Scope")
                    .selected_text(scope_name(s, &self.group.scope))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.group.scope, Scope::Server, "Entire server");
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
        if !create && !guest {
            ui.collapsing("Online members · changes apply immediately", |ui| {
                for member in s.members.values() {
                    let mut enabled = member.groups.contains(&id);
                    if ui
                        .checkbox(
                            &mut enabled,
                            format!("{} · #{}", member.nick, member.session),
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
            });
        }
        let problem = if !valid_name(&self.group.name) {
            Some("Enter a name without control characters, up to 128 bytes.")
        } else if guest && self.group.permissions.power(Permission::Join).is_none() {
            Some("Guests must have the Join permission.")
        } else if matches!(self.group.scope,Scope::Channel(c) if !s.channels.contains_key(&c)) {
            Some("The selected channel was deleted.")
        } else {
            None
        };
        if let Some(msg) = problem {
            error(ui, msg);
        }
        ui.separator();
        if ui
            .horizontal_wrapped(|ui| {
                if !admin
                    && ui
                        .add_enabled(
                            problem.is_none() && !self.deleting,
                            egui::Button::new(if create { "Create" } else { "Save" }),
                        )
                        .clicked()
                {
                    send(ClientPacket::SaveGroup(self.group.clone()));
                    return true;
                }
                ui.button("Back without saving").clicked()
            })
            .inner
        {
            return true;
        }
        if !create
            && !admin
            && !guest
            && confirm(
                ui,
                &mut self.deleting,
                "Remove group from all members?",
                "Delete group",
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

    fn build(&self, protocol: Protocol) -> Result<Ban, &'static str> {
        let uid = (!self.uid.trim().is_empty())
            .then(|| {
                blake3::Hash::from_hex(self.uid.trim())
                    .map(|h| Uid(*h.as_bytes()))
                    .map_err(|_| "UID must be 64 hexadecimal digits.")
            })
            .transpose()?;
        let ip = (!self.ip.trim().is_empty())
            .then(|| {
                self.ip
                    .trim()
                    .parse()
                    .map_err(|_| "Enter an IPv4 or IPv6 address without a port.")
            })
            .transpose()?;
        let target = match (uid, ip) {
            (Some(_), Some(_)) if protocol == Protocol::TeamSpeak => {
                return Err("Create separate client and IP bans on TeamSpeak.");
            }
            (Some(u), Some(ip)) => BanTarget::Both(u, ip),
            (Some(u), None) => BanTarget::User(u),
            (None, Some(ip)) => BanTarget::Ip(ip),
            (None, None) => return Err("Specify a UID or IP address."),
        };
        if self.reason.len() > 512 {
            return Err("Reason exceeds 512 bytes.");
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
            ui.strong(format!("Replacing ban #{id}"));
            ui.small("Create the new entry first, then confirm removing the previous one.");
            if let Some((previous_max, new)) = &self.replacement {
                if s.bans.get(id) == Some(old)
                    && s.bans.iter().any(|(n, b)| {
                        n > previous_max && b == new && b.expires_unix_s.is_none_or(|t| t > now())
                    })
                {
                    if ui.button(format!("Remove previous ban #{id}")).clicked() {
                        send(ClientPacket::Unban(*id));
                        send(ClientPacket::ListBans);
                        *self = Self::default();
                        return;
                    }
                } else {
                    ui.label("Both entries are not yet confirmed. Refresh the list and check the server response.");
                }
            }
        } else {
            ui.strong("New Ban");
        }
        if self.replacement.is_none() {
            ComboBox::from_id_salt("member")
                .selected_text("Select member UID")
                .show_ui(ui, |ui| {
                    for m in s.members.values().filter(|m| m.session != s.session) {
                        ui.selectable_value(
                            &mut self.uid,
                            m.uid.to_string(),
                            format!("{} · #{}", m.nick, m.session),
                        );
                    }
                });
            ui.add(
                egui::TextEdit::singleline(&mut self.uid)
                    .hint_text("UID")
                    .desired_width(f32::INFINITY),
            );
            ui.add(egui::TextEdit::singleline(&mut self.ip).hint_text("IP address"));
            if s.protocol == Protocol::TeamSpeak {
                ui.small("Select an online member or enter an IP address, not both.");
            } else {
                ui.small("If both fields are filled, matching either UID or IP is sufficient.");
            }
            ui.add(egui::TextEdit::singleline(&mut self.reason).hint_text("Reason"));
            ui.horizontal_wrapped(|ui| {
                ui.label("Duration from now");
                ui.add(DragValue::new(&mut self.minutes).suffix(" min"));
                ui.label("0 — permanent");
            });
            match self.build(s.protocol) {
                Err(msg) => error(ui, msg),
                Ok(ban) => {
                    if ui.button("Create ban").clicked() {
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
        if self.editing.is_some() && ui.button("Finish without removing previous").clicked() {
            *self = Self::default();
        }
        ui.separator();
        ui.horizontal(|ui| {
            ui.strong("Active Bans");
            if ui.button("Refresh").clicked() {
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
                || "permanent".into(),
                |t| format!("{} min left", (t - time).div_ceil(60)),
            );
            ui.strong(format!("#{id} · {duration}"));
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
                    if ui.button("Edit").clicked() {
                        *self = Self::edit(id, b);
                        ui.scroll_to_rect(egui::Rect::from_pos(top), Some(egui::Align::TOP));
                    }
                    if self
                        .removing
                        .as_ref()
                        .is_some_and(|(n, old)| *n == id && old == b)
                    {
                        if ui.button("Confirm removal").clicked() {
                            send(ClientPacket::Unban(id));
                            send(ClientPacket::ListBans);
                            self.removing = None;
                        }
                        if ui.button("Cancel").clicked() {
                            self.removing = None;
                        }
                    } else if ui.button("Remove").clicked() {
                        self.removing = Some((id, b.clone()));
                    }
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combined_ban_is_caber_only() {
        let mut form = BanForm {
            uid: Uid([1; 32]).to_string(),
            ip: "192.0.2.1".into(),
            ..Default::default()
        };
        assert!(matches!(
            form.build(Protocol::Caber).unwrap().target,
            BanTarget::Both(..)
        ));
        assert!(form.build(Protocol::TeamSpeak).is_err());
        form.uid.clear();
        assert!(matches!(
            form.build(Protocol::TeamSpeak).unwrap().target,
            BanTarget::Ip(_)
        ));
    }
}
