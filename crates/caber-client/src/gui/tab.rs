use super::*;
use std::collections::BTreeSet;

pub(super) struct Link<'a> {
    pub id: u64,
    pub view: &'a View,
    pub live: &'a Live,
    pub tx: &'a mpsc::UnboundedSender<Cmd>,
    pub mods: &'a caber_client::mods::ModManager,
}
impl Link<'_> {
    fn send(&self, p: C) {
        let _ = self.tx.send(Cmd::Packet(self.id, self.view.generation, p));
    }
    fn whisper(&self, targets: Vec<WhisperTarget>) {
        let _ = self
            .tx
            .send(Cmd::Whisper(self.id, self.view.generation, targets));
    }
}
#[derive(Default, PartialEq, Copy, Clone)]
enum Item {
    #[default]
    Server,
    Channel(u32),
    User(u32),
}
#[derive(Copy, Clone)]
enum Prompt {
    Key,
    Rename,
    Join(u32),
    Poke(u32),
    Kick(u32, ScopeKind),
    Ban(Uid),
}
#[derive(Copy, Clone)]
enum ScopeKind {
    Server,
    Channel(u32),
}
impl Prompt {
    fn title(self) -> &'static str {
        match self {
            Self::Key => "Privilege Key",
            Self::Rename => "New Nickname",
            Self::Join(_) => "Channel Password",
            Self::Poke(_) => "Poke Member",
            Self::Kick(..) => "Kick · Reason",
            Self::Ban(_) => "Ban UID · Reason",
        }
    }
    fn packet(self, text: String, minutes: u32) -> C {
        match self {
            Self::Key => C::UsePrivilegeKey(text),
            Self::Rename => C::Rename(text),
            Self::Join(channel) => C::Join {
                channel,
                password: Some(text),
            },
            Self::Poke(id) => C::Poke(id, text),
            Self::Kick(session, kind) => C::Kick {
                session,
                scope: match kind {
                    ScopeKind::Channel(c) => Scope::Channel(c),
                    ScopeKind::Server => Scope::Server,
                },
                reason: text,
            },
            Self::Ban(uid) => C::Ban(Ban {
                target: BanTarget::User(uid),
                reason: text,
                expires_unix_s: (minutes != 0).then(|| {
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs()
                        + 60 * u64::from(minutes)
                }),
            }),
        }
    }
}
#[derive(Debug, Default, PartialEq, Eq, Clone)]
enum ChatView {
    #[default]
    All,
    Server,
    Channel(u32),
    Private(u32),
}

#[derive(Default)]
pub(super) struct Tab {
    admin: Option<Admin>,
    pub files: files::Files,
    pub info: Option<ConnectionInfo>,
    prompt: Option<(Prompt, String, u32)>,
    selection: Item,
    folded: BTreeSet<u32>,
    log: VecDeque<String>,
    chat: ChatView,
    private: BTreeMap<u32, String>,
    unread_server: usize,
    unread_channel: usize,
    unread: BTreeMap<u32, usize>,
    drafts: BTreeMap<String, String>,
    last: u64,
    targets: Vec<WhisperTarget>,
    whisper_open: bool,
    icons: BTreeMap<u32, (Vec<u8>, egui::TextureHandle)>,
}
fn nick(s: &State, id: u32) -> String {
    s.sender_name(id)
}
fn spacer(c: &Channel) -> Option<&str> {
    let (tag, name) = c.name.split_once(']')?;
    ["[spacer", "[cspacer", "[rspacer", "[lspacer", "[*spacer"]
        .iter()
        .any(|prefix| tag.starts_with(prefix))
        .then_some(name.trim())
}
fn conversation(me: u32, sender: u32, chat: &Chat) -> Chat {
    match chat {
        Chat::Private(_) if sender != me => Chat::Private(sender),
        _ => chat.clone(),
    }
}
impl Tab {
    pub fn changed(&mut self, s: &State) -> bool {
        let mut changed = false;
        let count = s.message_count.saturating_sub(self.last) as usize;
        self.last = s.message_count;
        for (sender, chat, _, _) in s.history.iter().skip(s.history.len().saturating_sub(count)) {
            if *sender != s.session {
                changed = true;
                match conversation(s.session, *sender, chat) {
                    Chat::Server => {
                        if !matches!(self.chat, ChatView::All | ChatView::Server) {
                            self.unread_server = self.unread_server.saturating_add(1);
                        }
                    }
                    Chat::Channel(_) => {
                        if !matches!(self.chat, ChatView::All | ChatView::Channel(_)) {
                            self.unread_channel = self.unread_channel.saturating_add(1);
                        }
                    }
                    Chat::Private(peer) => {
                        self.private.insert(peer, nick(s, peer));
                        if self.chat != ChatView::Private(peer) && self.chat != ChatView::All {
                            *self.unread.entry(peer).or_insert(0) += 1;
                        }
                    }
                }
            }
        }
        changed
    }
    pub fn log(&mut self, line: String) {
        if self.log.len() >= 100 {
            self.log.pop_front();
        }
        self.log.push_back(line);
    }
    fn ask(&mut self, p: Prompt) {
        self.prompt = Some((p, String::new(), 0));
    }
    pub fn menus(&mut self, ui: &mut Ui, s: &State, send: &mut dyn FnMut(C)) {
        ui.menu_button("Server", |ui| {
            if menu(ui, "Change nickname…") {
                self.ask(Prompt::Rename);
            }
            if menu(ui, "Use Privilege Key…") {
                self.ask(Prompt::Key);
            }
            if menu(ui, "New channel…") {
                self.admin = Some(Admin::channel(s, None, None));
            }
            if menu(ui, "Groups & permissions…") {
                self.admin = Some(Admin::groups());
            }
            if menu(ui, "Bans…") {
                send(C::ListBans);
                self.admin = Some(Admin::bans());
            }
            if menu(ui, "Whisper list…") {
                self.whisper_open = true;
            }
        });
    }
    fn join(&mut self, l: &Link, c: &Channel) {
        if c.locked {
            self.ask(Prompt::Join(c.id));
        } else {
            l.send(C::Join {
                channel: c.id,
                password: None,
            });
        }
    }
    fn user_menu(&mut self, ui: &mut Ui, l: &Link, m: &Member) {
        let s = &l.view.state;
        let id = m.session;
        ui.strong(&m.nick);
        if menu(ui, "Copy UID") {
            ui.ctx().copy_text(m.uid.to_string());
        }
        if menu(ui, "Connection stats") {
            self.selection = Item::User(id);
            l.send(C::Inspect(id));
        }
        if id == s.session {
            if menu(ui, "Change nickname…") {
                self.ask(Prompt::Rename);
            }
        } else {
            if menu(ui, "Private message") {
                self.private.insert(id, m.nick.clone());
                self.chat = ChatView::Private(id);
            }
            if menu(ui, "Poke…") {
                self.ask(Prompt::Poke(id));
            }
            if menu(ui, "Whisper to member") {
                self.targets = vec![WhisperTarget::User(m.uid)];
                l.whisper(self.targets.clone());
            }
            if menu(ui, "Member volume") {
                self.selection = Item::User(id);
            }
            ui.separator();
            if menu(
                ui,
                if m.talk_granted {
                    "Revoke talk power"
                } else {
                    "Grant talk power"
                },
            ) {
                l.send(C::GrantTalk(id, !m.talk_granted));
            }
            ui.menu_button("Move", |ui| {
                egui::ScrollArea::vertical()
                    .max_height(280.)
                    .show(ui, |ui| {
                        for c in s.channels.values() {
                            if menu(ui, &c.name) {
                                l.send(C::Move(id, c.id));
                            }
                        }
                    });
            });
            if menu(ui, "Kick from channel…") {
                self.ask(Prompt::Kick(id, ScopeKind::Channel(m.channel)));
            }
            if menu(ui, "Kick from server…") {
                self.ask(Prompt::Kick(id, ScopeKind::Server));
            }
            if menu(ui, "Ban…") {
                self.ask(Prompt::Ban(m.uid));
            }
        }
        ui.menu_button("Group membership", |ui| {
            egui::ScrollArea::vertical()
                .max_height(300.)
                .show(ui, |ui| {
                    for g in s.groups.values() {
                        let mut enabled = m.groups.contains(&g.id);
                        if ui
                            .checkbox(&mut enabled, format!("{} · #{}", g.name, g.id))
                            .changed()
                        {
                            l.send(C::SetMembership {
                                uid: m.uid,
                                group: g.id,
                                enabled,
                            });
                        }
                    }
                });
        });
    }
    fn member(&mut self, ui: &mut Ui, l: &Link, m: &Member) {
        let id = m.session;
        let me = id == l.view.state.session;
        let talking = l.live.speaking.contains(&(l.id, id));
        let glyph = if talking {
            icon::WAVEFORM
        } else if m.status.away {
            icon::MOON
        } else if m.status.deafened {
            icon::SPEAKER_SLASH
        } else if m.status.muted {
            icon::MICROPHONE_SLASH
        } else {
            icon::USER
        };
        let color = if talking { GREEN } else { DIM };
        ui.horizontal(|ui| {
            ui.add_space(24.);
            ui.colored_label(color, Text::new(glyph).size(16.));
            let r = ui.selectable_label(
                self.selection == Item::User(id),
                Text::new(if me {
                    format!("{} (you)", m.nick)
                } else {
                    m.nick.clone()
                })
                .color(if talking { GREEN } else { INK }),
            );
            if r.clicked() || r.secondary_clicked() {
                self.selection = Item::User(id);
            }
            if r.double_clicked() && !me {
                self.chat = ChatView::Private(id);
                self.private.insert(id, m.nick.clone());
            }
            r.context_menu(|ui| self.user_menu(ui, l, m));
            if m.talk_granted {
                ui.colored_label(GREEN, icon::MICROPHONE)
                    .on_hover_text("Talk power granted");
            }
            for group in m.groups.iter().filter_map(|g| l.view.state.groups.get(g)) {
                if let Some(data) = &group.icon {
                    if self
                        .icons
                        .get(&group.id)
                        .is_none_or(|(pixels, _)| pixels != data)
                    {
                        let img = egui::ColorImage::from_rgba_unmultiplied([16, 16], data);
                        self.icons.insert(
                            group.id,
                            (
                                data.clone(),
                                ui.ctx().load_texture(
                                    &group.name,
                                    img,
                                    egui::TextureOptions::LINEAR,
                                ),
                            ),
                        );
                    }
                    ui.image((self.icons[&group.id].1.id(), egui::vec2(16., 16.)))
                        .on_hover_text(&group.name);
                }
            }
        });
    }
    fn tree(&mut self, ui: &mut Ui, l: &Link) {
        ui.spacing_mut().item_spacing = egui::vec2(4., 2.);
        ui.spacing_mut().button_padding = egui::vec2(6., 3.);
        let s = &l.view.state;
        self.icons
            .retain(|id, _| s.groups.get(id).is_some_and(|g| g.icon.is_some()));
        card(ui, |ui| {
            ui.horizontal(|ui| {
                let root = ui.selectable_label(
                    self.selection == Item::Server,
                    Text::new(format!("{}  {}", icon::BROADCAST, s.name))
                        .color(INK)
                        .strong()
                        .size(14.5),
                );
                if root.clicked() {
                    self.selection = Item::Server;
                }
                root.context_menu(|ui| {
                    if menu(ui, "Create channel…") {
                        self.admin = Some(Admin::channel(s, None, None));
                    }
                    if menu(ui, "Groups & permissions…") {
                        self.admin = Some(Admin::groups());
                    }
                    if menu(ui, "Privilege key…") {
                        self.ask(Prompt::Key);
                    }
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (proto_lbl, proto_col) = match s.protocol {
                        caber_client::profile::Protocol::Caber => ("Caber", ACCENT),
                        caber_client::profile::Protocol::TeamSpeak => ("TS3", MINT),
                    };
                    badge(ui, proto_lbl, proto_col);
                });
            });
            ui.colored_label(
                DIM,
                Text::new(format!(
                    "{}  {} / {} online   ·   {} channels",
                    icon::USERS,
                    s.members.len(),
                    s.slots,
                    s.channels.len()
                ))
                .size(12.),
            );
        });
        ui.add_space(6.);
        let mut children = BTreeMap::new();
        let mut members = BTreeMap::new();
        for c in s.channels.values() {
            children
                .entry(c.parent.filter(|p| s.channels.contains_key(p)))
                .or_insert_with(Vec::new)
                .push(c);
        }
        for m in s.members.values() {
            members.entry(m.channel).or_insert_with(Vec::new).push(m);
        }
        for v in children.values_mut() {
            v.sort_by_key(|c| (c.order, c.id));
        }
        let mut stack = vec![(None, 0)];
        while let Some((parent, depth)) = stack.pop() {
            if let Some(id) = parent {
                let c = &s.channels[&id];
                let folded = self.folded.contains(&id);
                let inside = s.me().is_some_and(|m| m.channel == id);
                let peers = members.get(&id);
                ui.horizontal(|ui| {
                    ui.add_space(12. * depth.min(20) as f32);
                    if let Some(name) = spacer(c) {
                        let label = if c.name.starts_with("[*spacer") {
                            name.repeat(8)
                        } else {
                            name.to_owned()
                        };
                        let font = egui::FontId::proportional(13.);
                        let text = ui.painter().layout_no_wrap(label, font, MINT);
                        let width = ui
                            .clip_rect()
                            .width()
                            .min(ui.available_width())
                            .max(text.size().x + 20.);
                        let (rect, r) =
                            ui.allocate_exact_size(egui::vec2(width, 22.), egui::Sense::click());
                        let x = if c.name.starts_with("[lspacer") {
                            rect.left() + 4.
                        } else if c.name.starts_with("[rspacer") {
                            rect.right() - text.size().x - 4.
                        } else {
                            rect.center().x - text.size().x / 2.
                        };
                        let y = rect.center().y;
                        let stroke = egui::Stroke::new(
                            1_f32,
                            if r.hovered() || self.selection == Item::Channel(id) {
                                ACCENT
                            } else {
                                Color::from_rgb(56, 94, 98)
                            },
                        );
                        if x > rect.left() + 8. {
                            ui.painter().hline(rect.left()..=x - 7., y, stroke);
                        }
                        let end = x + text.size().x + 7.;
                        if end < rect.right() {
                            ui.painter().hline(end..=rect.right(), y, stroke);
                        }
                        ui.painter()
                            .galley(egui::pos2(x, y - text.size().y / 2.), text, MINT);
                        if r.clicked() {
                            self.selection = Item::Channel(id);
                        }
                        r.context_menu(|ui| {
                            if menu(ui, "Edit spacer…") {
                                self.admin = Some(Admin::channel(s, Some(id), c.parent));
                            }
                        });
                        return;
                    }
                    let size = egui::vec2(22., 24.);
                    if peers.is_some() || children.contains_key(&parent) {
                        let glyph = if folded {
                            icon::CARET_RIGHT
                        } else {
                            icon::CARET_DOWN
                        };
                        if ui
                            .add_sized(
                                size,
                                egui::Button::new(Text::new(glyph).color(DIM).size(12.))
                                    .frame(false),
                            )
                            .on_hover_text(if folded { "Expand" } else { "Collapse" })
                            .clicked()
                            && !self.folded.remove(&id)
                        {
                            self.folded.insert(id);
                        }
                    } else {
                        ui.allocate_space(size);
                    }
                    let glyph = if c.locked {
                        icon::LOCK
                    } else {
                        icon::SPEAKER_HIGH
                    };
                    ui.colored_label(if inside { MINT } else { DIM }, Text::new(glyph).size(16.));
                    let r = ui
                        .selectable_label(
                            self.selection == Item::Channel(id),
                            if inside {
                                Text::new(&c.name).color(MINT).strong()
                            } else {
                                Text::new(&c.name).color(INK)
                            },
                        )
                        .on_hover_text(&c.topic);
                    if r.clicked() || r.secondary_clicked() {
                        self.selection = Item::Channel(id);
                    }
                    if r.double_clicked() {
                        self.join(l, c);
                    }
                    r.context_menu(|ui| {
                        if menu(ui, "Join") {
                            self.join(l, c);
                        }
                        if menu(ui, "Subscribe") {
                            l.send(C::Subscribe(id, true));
                        }
                        if menu(ui, "Unsubscribe") {
                            l.send(C::Subscribe(id, false));
                        }
                        if menu(ui, "Files…") {
                            self.files.open(id);
                        }
                        if menu(ui, "Whisper to channel") {
                            self.targets = vec![WhisperTarget::Channel(id)];
                            l.whisper(self.targets.clone());
                        }
                        ui.separator();
                        if menu(ui, "Create subchannel…") {
                            self.admin = Some(Admin::channel(s, None, Some(id)));
                        }
                        if menu(ui, "Edit or delete…") {
                            self.admin = Some(Admin::channel(s, Some(id), c.parent));
                        }
                    });
                    let count = peers.map_or(0, Vec::len);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add_space(8.);
                        ui.colored_label(
                            if inside { MINT } else { DIM },
                            Text::new(count.to_string()).monospace(),
                        )
                        .on_hover_text("Visible channel members");
                    });
                });
                if folded {
                    continue;
                }
                if let Some(peers) = peers {
                    for m in peers {
                        ui.horizontal(|ui| {
                            ui.add_space(12. * depth.min(20) as f32);
                            self.member(ui, l, m);
                        });
                    }
                }
            }
            if let Some(list) = children.get(&parent) {
                for c in list.iter().rev() {
                    stack.push((Some(c.id), depth + 1));
                }
            }
        }
    }
    fn details(&mut self, ui: &mut Ui, l: &Link, prefs: &Preferences) -> Option<(Uid, u16)> {
        let s = &l.view.state;
        ui.add_space(4.);
        match self.selection {
            Item::Channel(id) => {
                if let Some(c) = s.channels.get(&id) {
                    card(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.heading(&c.name);
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    badge(ui, &format!("{} kbps", c.bitrate_kbps), MINT);
                                    badge(ui, &format!("Opus {:?}", c.profile), ACCENT);
                                    if c.locked {
                                        badge(ui, "Locked", RED);
                                    }
                                },
                            );
                        });
                        ui.colored_label(
                            DIM,
                            format!(
                                "Channel #{id}   ·   Slots: {}",
                                c.slots.map_or("unlimited".into(), |v| v.to_string()),
                            ),
                        );
                        if !c.topic.is_empty() {
                            ui.add_space(6.);
                            ui.separator();
                            ui.add_space(4.);
                            ui.label(&c.topic);
                        }
                        ui.add_space(10.);
                        ui.horizontal_wrapped(|ui| {
                            if spacer(c).is_none()
                                && primary(ui, &format!("{}  Join channel", icon::SIGN_IN))
                            {
                                self.join(l, c);
                            }
                            if ui.button(format!("{}  Files", icon::FOLDER)).clicked() {
                                self.files.open(id);
                            }
                            if ui
                                .button(format!("{}  Edit", icon::PENCIL_SIMPLE))
                                .clicked()
                            {
                                self.admin = Some(Admin::channel(s, Some(id), c.parent));
                            }
                        });
                    });
                } else {
                    ui.weak("Channel deleted");
                }
            }
            Item::User(id) => {
                if let Some(m) = s.members.get(&id) {
                    let mut changed_volume = None;
                    card(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.heading(&m.nick);
                            if id == s.session {
                                badge(ui, "You", MINT);
                            }
                        });
                        ui.colored_label(
                            DIM,
                            format!(
                                "Session #{id}   ·   {}",
                                s.channels.get(&m.channel).map_or("—", |c| &c.name)
                            ),
                        );
                        ui.add_space(4.);
                        ui.monospace(m.uid.to_string());
                        let group_names: Vec<_> = m
                            .groups
                            .iter()
                            .filter_map(|g| s.groups.get(g))
                            .map(|g| g.name.as_str())
                            .collect();
                        if !group_names.is_empty() {
                            ui.add_space(4.);
                            ui.horizontal_wrapped(|ui| {
                                for g in group_names {
                                    badge(ui, g, ACCENT);
                                }
                            });
                        }
                        if id != s.session {
                            ui.add_space(8.);
                            let mut v = *prefs.volume.get(&m.uid.to_string()).unwrap_or(&100);
                            if ui
                                .add(
                                    egui::Slider::new(&mut v, 0..=200)
                                        .suffix(" %")
                                        .text("Volume"),
                                )
                                .changed()
                            {
                                changed_volume = Some((m.uid, v));
                            }
                        }
                        ui.add_space(8.);
                        ui.horizontal_wrapped(|ui| {
                            if id != s.session
                                && primary(ui, &format!("{}  Private Message", icon::CHAT))
                            {
                                self.private.insert(id, m.nick.clone());
                                self.chat = ChatView::Private(id);
                            }
                            if id != s.session
                                && ui.button(format!("{}  Poke", icon::BELL_RINGING)).clicked()
                            {
                                self.ask(Prompt::Poke(id));
                            }
                            if ui.button(format!("{}  Stats", icon::CHART_BAR)).clicked() {
                                l.send(C::Inspect(id));
                            }
                            ui.menu_button("More actions", |ui| self.user_menu(ui, l, m));
                        });
                        if let Some(i) = self
                            .info
                            .as_ref()
                            .filter(|i| i.session == id && i.uid == m.uid)
                        {
                            ui.add_space(8.);
                            ui.separator();
                            ui.colored_label(
                                DIM,
                                format!(
                                    "{}  ·  {} s  ·  {} bps\nPing {:.1} ms  ·  Jitter {:.1} ms  ·  Loss {:.2} %",
                                    i.os,
                                    i.uptime_s,
                                    i.bitrate_bps,
                                    i.ping_us as f32 / 1000.,
                                    i.jitter_us as f32 / 1000.,
                                    i.loss_basis_points as f32 / 100.
                                ),
                            );
                        }
                    });
                    if changed_volume.is_some() {
                        return changed_volume;
                    }
                } else {
                    ui.weak("Member disconnected");
                }
            }
            Item::Server => {
                card(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.heading(&s.name);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let (proto, col) = match s.protocol {
                                caber_client::profile::Protocol::Caber => {
                                    ("QUIC / TLS 1.3", ACCENT)
                                }
                                caber_client::profile::Protocol::TeamSpeak => ("TeamSpeak 3", MINT),
                            };
                            badge(ui, proto, col);
                        });
                    });
                    ui.colored_label(
                        DIM,
                        format!(
                            "{}  {} / {} members   ·   {} channels",
                            icon::USERS,
                            s.members.len(),
                            s.slots,
                            s.channels.len()
                        ),
                    );
                    if !s.message.is_empty() {
                        ui.add_space(8.);
                        ui.separator();
                        ui.add_space(4.);
                        ui.label(&s.message);
                    }
                });
                if let (Some(me), Some(room)) = (s.me(), s.room()) {
                    ui.add_space(8.);
                    card(ui, |ui| {
                        ui.label(
                            Text::new(format!("{}  Current Channel", icon::HEADPHONES))
                                .size(13.5)
                                .strong()
                                .color(MINT),
                        );
                        ui.add_space(4.);
                        ui.label(
                            Text::new(format!("{}   in   #{}", me.nick, room.name))
                                .color(INK)
                                .strong(),
                        );
                        ui.colored_label(
                            DIM,
                            format!("Opus {:?}   ·   {} kbps", room.profile, room.bitrate_kbps),
                        );
                        ui.add_space(6.);
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .button(format!("{}  Use Privilege Key…", icon::KEY))
                                .clicked()
                            {
                                self.ask(Prompt::Key);
                            }
                            if ui
                                .button(format!("{}  Channel Files", icon::FOLDER))
                                .clicked()
                            {
                                self.files.open(room.id);
                            }
                        });
                    });
                }
            }
        }
        None
    }
    fn chat(&mut self, ui: &mut Ui, l: &Link) {
        let s = &l.view.state;
        let room_id = s.me().map(|m| m.channel);
        let room_name = s.room().map_or("Channel", |c| c.name.as_str());
        if let ChatView::Channel(_) = self.chat {
            if let Some(id) = room_id {
                self.chat = ChatView::Channel(id);
            }
        }

        egui::ScrollArea::horizontal()
            .id_salt("chats")
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if pill_tab(
                        ui,
                        self.chat == ChatView::All,
                        &format!("{}  All", icon::CHAT_CIRCLE_TEXT),
                    )
                    .clicked()
                    {
                        self.chat = ChatView::All;
                    }
                    let server_lbl = if self.unread_server > 0 {
                        format!("{}  Server ({})", icon::BROADCAST, self.unread_server)
                    } else {
                        format!("{}  Server", icon::BROADCAST)
                    };
                    if pill_tab(ui, self.chat == ChatView::Server, &server_lbl).clicked() {
                        self.chat = ChatView::Server;
                    }
                    if let Some(rid) = room_id {
                        let ch_lbl = if self.unread_channel > 0 {
                            format!("{}  #{} ({})", icon::CHAT, room_name, self.unread_channel)
                        } else {
                            format!("{}  #{room_name}", icon::CHAT)
                        };
                        if pill_tab(ui, self.chat == ChatView::Channel(rid), &ch_lbl).clicked() {
                            self.chat = ChatView::Channel(rid);
                        }
                    }
                    let mut closed = None;
                    for (&id, name) in &self.private {
                        let count = self.unread.get(&id).copied().unwrap_or(0);
                        let lbl = if count > 0 {
                            format!("{}  {name} ({count})", icon::USER)
                        } else {
                            format!("{}  {name}", icon::USER)
                        };
                        if pill_tab(ui, self.chat == ChatView::Private(id), &lbl).clicked() {
                            self.chat = ChatView::Private(id);
                        }
                        if tool(ui, icon::X, "Close private chat", DIM).clicked() {
                            closed = Some(id);
                        }
                    }
                    if let Some(id) = closed {
                        self.private.remove(&id);
                        self.unread.remove(&id);
                        if self.chat == ChatView::Private(id) {
                            self.chat = ChatView::All;
                        }
                    }
                })
            });

        match self.chat {
            ChatView::All => {
                self.unread_server = 0;
                self.unread_channel = 0;
                self.unread.clear();
            }
            ChatView::Server => self.unread_server = 0,
            ChatView::Channel(_) => self.unread_channel = 0,
            ChatView::Private(id) => {
                self.unread.remove(&id);
            }
        }

        let send_target = match self.chat {
            ChatView::All => room_id.map_or(Chat::Server, Chat::Channel),
            ChatView::Server => Chat::Server,
            ChatView::Channel(id) => Chat::Channel(id),
            ChatView::Private(id) => Chat::Private(id),
        };
        let key = format!("{:?}", self.chat);
        ui.separator();
        let height = (ui.available_height() - 44.).max(48.);
        ui.allocate_ui(egui::vec2(ui.available_width(), height), |ui| {
            egui::ScrollArea::vertical()
                .id_salt((l.id, &key))
                .stick_to_bottom(true)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let mut shown = 0usize;
                    for (sender, target, text, time) in &s.history {
                        let conv = conversation(s.session, *sender, target);
                        let visible = match &self.chat {
                            ChatView::All => true,
                            ChatView::Server => conv == Chat::Server,
                            ChatView::Channel(id) => conv == Chat::Channel(*id),
                            ChatView::Private(id) => conv == Chat::Private(*id),
                        };
                        if !visible {
                            continue;
                        }
                        shown += 1;
                        ui.horizontal_wrapped(|ui| {
                            ui.colored_label(
                                DIM,
                                Text::new(format!(
                                    "{:02}:{:02}",
                                    time / 3_600_000 % 24,
                                    time / 60_000 % 60
                                ))
                                .monospace()
                                .size(12.),
                            )
                            .on_hover_text("UTC");
                            if self.chat == ChatView::All {
                                match &conv {
                                    Chat::Server => badge(ui, "Server", ACCENT),
                                    Chat::Private(peer) => {
                                        let peer_name = nick(s, *peer);
                                        badge(ui, &format!("PM · {peer_name}"), GREEN);
                                    }
                                    Chat::Channel(cid) => {
                                        let ch = s
                                            .channels
                                            .get(cid)
                                            .map_or("Channel", |c| c.name.as_str());
                                        badge(ui, &format!("#{ch}"), DIM);
                                    }
                                }
                            }
                            let name_color = if *sender == 0 {
                                ACCENT
                            } else if *sender == s.session {
                                MINT
                            } else {
                                GREEN
                            };
                            ui.label(
                                Text::new(format!("{}:", nick(s, *sender)))
                                    .color(name_color)
                                    .strong(),
                            );
                            ui.label(Text::new(text).color(INK));
                        });
                    }
                    if shown == 0 {
                        ui.add_space(12.);
                        ui.colored_label(DIM, "No messages yet. Type below to start chatting.");
                    }
                });
        });
        let placeholder = match &send_target {
            Chat::Server => "Message Server…".to_owned(),
            Chat::Channel(cid) => {
                let ch = s.channels.get(cid).map_or(room_name, |c| c.name.as_str());
                format!("Message #{ch}…")
            }
            Chat::Private(peer) => format!("Private message to {}…", nick(s, *peer)),
        };
        ui.horizontal(|ui| {
            let draft = self.drafts.entry(key).or_default();
            let input = ui.add(
                egui::TextEdit::singleline(draft)
                    .margin(egui::Margin::symmetric(10, 7))
                    .hint_text(placeholder)
                    .desired_width((ui.available_width() - 88.).max(80.)),
            );
            let go = input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (primary(ui, &format!("{} Send", icon::PAPER_PLANE_RIGHT)) || go)
                && !draft.trim().is_empty()
            {
                let raw = std::mem::take(draft);
                let mod_ctx = caber_client::mods::ModContext {
                    nick: s.me().map_or("", |m| m.nick.as_str()),
                    channel: s.room().map_or("", |r| r.name.as_str()),
                    server: &s.name,
                    args: "",
                };
                if let Some(act) = l.mods.run_command(&raw, &mod_ctx) {
                    match act {
                        caber_client::mods::ModAction::Chat(msg) => {
                            if msg.len() <= 8192 {
                                l.send(C::Message(send_target, msg));
                            }
                        }
                        caber_client::mods::ModAction::Log(msg) => self.log(msg),
                        caber_client::mods::ModAction::Rename(nick) => l.send(C::Rename(nick)),
                    }
                } else if raw.len() <= 8192 {
                    l.send(C::Message(send_target, raw));
                } else {
                    self.log("Message exceeds 8192 bytes".into());
                }
                input.request_focus();
            }
        });
    }
    fn dialogs(&mut self, ctx: &egui::Context, l: &Link) {
        let s = &l.view.state;
        let mut send = |p| l.send(p);
        self.files.show(ctx, s, l.view.transfers.clone(), &mut send);
        if let Some(a) = &mut self.admin {
            if !a.show(ctx, s, &mut send) {
                self.admin = None;
            }
        }
        if let Some((kind, text, minutes)) = &mut self.prompt {
            let mut open = true;
            let mut go = false;
            egui::Window::new(kind.title())
                .open(&mut open)
                .collapsible(false)
                .show(ctx, |ui| {
                    let input = ui.add(
                        egui::TextEdit::singleline(text)
                            .password(matches!(kind, Prompt::Key | Prompt::Join(_)))
                            .desired_width(345.),
                    );
                    if matches!(kind, Prompt::Ban(_)) {
                        ui.add(egui::DragValue::new(minutes).suffix(" min · 0 permanent"));
                    }
                    go = primary(ui, "Confirm")
                        || input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                });
            if go {
                l.send(kind.packet(std::mem::take(text), *minutes));
            }
            if go || !open {
                self.prompt = None;
            }
        }
        let mut open = self.whisper_open;
        egui::Window::new("Whisper List")
            .open(&mut open)
            .show(ctx, |ui| {
                ui.label(format!("Selected: {} / 256", self.targets.len()));
                egui::ScrollArea::vertical()
                    .max_height(300.)
                    .show(ui, |ui| {
                        let mut target = |t, label: String| {
                            let mut yes = self.targets.contains(&t);
                            if ui.checkbox(&mut yes, label).changed() {
                                if yes && self.targets.len() < 256 {
                                    self.targets.push(t);
                                } else {
                                    self.targets.retain(|v| *v != t);
                                }
                            }
                        };
                        for m in s.members.values().filter(|m| m.session != s.session) {
                            target(WhisperTarget::User(m.uid), format!("Member · {}", m.nick));
                        }
                        for c in s.channels.values() {
                            target(
                                WhisperTarget::Channel(c.id),
                                format!("Channel · {}", c.name),
                            );
                        }
                        for g in s.groups.values() {
                            target(WhisperTarget::Group(g.id), format!("Group · {}", g.name));
                        }
                    });
                if primary(ui, "Apply list") {
                    l.whisper(self.targets.clone());
                }
                if ui.button("Disable and clear").clicked() {
                    self.targets.clear();
                    l.whisper(vec![]);
                }
            });
        self.whisper_open = open;
    }
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        l: &Link,
        prefs: &Preferences,
    ) -> Option<(Uid, u16)> {
        egui::TopBottomPanel::bottom("chat")
            .resizable(true)
            .default_height(218.)
            .height_range(140. ..=ctx.screen_rect().height() * 0.55)
            .show(ctx, |ui| self.chat(ui, l));
        egui::SidePanel::left("channels")
            .resizable(true)
            .default_width(345.)
            .width_range(210. ..=ctx.screen_rect().width() * 0.62)
            .show(ctx, |ui| {
                egui::ScrollArea::both()
                    .id_salt(("tree", l.id))
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.tree(ui, l));
            });
        let result = egui::CentralPanel::default()
            .frame(
                egui::Frame::central_panel(&ctx.style())
                    .fill(BG)
                    .inner_margin(16),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt(("details", l.id))
                    .show(ui, |ui| {
                        if let Some(line) = self.log.back() {
                            ui.colored_label(DIM, line);
                            ui.collapsing("Server Log", |ui| {
                                for line in self.log.iter().rev() {
                                    ui.label(line);
                                }
                            });
                        }
                        self.details(ui, l, prefs)
                    })
                    .inner
            })
            .inner;
        self.dialogs(ctx, l);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unread_tracks_messages_even_with_same_timestamp() {
        let mut tab = Tab {
            chat: ChatView::Server,
            ..Default::default()
        };
        let mut state = State {
            session: 7,
            ..Default::default()
        };
        for id in [8, 9, 8] {
            state
                .history
                .push_back((id, Chat::Private(7), "hi".into(), 123));
            state.message_count += 1;
            assert!(tab.changed(&state));
            assert!(!tab.changed(&state));
        }
        assert_eq!(tab.unread, BTreeMap::from([(8, 2), (9, 1)]));
    }
    #[test]
    fn private_threads_follow_peer_not_destination() {
        assert_eq!(conversation(7, 9, &Chat::Private(7)), Chat::Private(9));
        assert_eq!(conversation(7, 7, &Chat::Private(9)), Chat::Private(9));
        assert_ne!(conversation(7, 8, &Chat::Private(7)), Chat::Private(9));
        assert_eq!(conversation(7, 8, &Chat::Channel(7)), Chat::Channel(7));
    }
}
