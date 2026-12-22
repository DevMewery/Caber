use crate::{
    ADMIN, GUEST, LOBBY, Shared, State, files,
    state::{Result, now_ms},
    storage,
};
use sorcery_proto::{
    packets::{ClientPacket as C, ServerPacket as S, *},
    permissions::{Permission as P, Permissions},
};

fn require(ok: bool) -> Result {
    ok.then_some(()).ok_or(Failure::Denied)
}

// Expensive password work runs outside the state lock. Revalidate the hash
// after reacquiring it so a concurrent password change invalidates this join.
pub(crate) async fn dispatch(shared: &Shared, id: u32, mut packet: C) -> Result {
    let mut verified = None;
    match &mut packet {
        C::Join { channel, password } => {
            let hash = shared
                .state
                .lock()
                .await
                .catalog
                .passwords
                .get(channel)
                .cloned();
            if let Some(hash) = hash {
                let plain = password.take().ok_or(Failure::Authentication)?;
                shared.verify(hash.clone(), plain).await?;
                verified = Some(hash);
            }
        }
        C::SaveChannel {
            channel,
            password: PasswordChange::Set(value),
            create,
        } => {
            shared.state.lock().await.check_edit(id, channel, *create)?;
            let plain = std::mem::take(value);
            let permit = shared
                .passwords
                .clone()
                .try_acquire_owned()
                .map_err(|_| Failure::RateLimited)?;
            *value = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                storage::hash_password(&plain)
            })
            .await
            .map_err(|_| Failure::Internal)?
            .map_err(|_| Failure::Internal)?;
        }
        _ => (),
    }
    let mut state = shared.state.lock().await;
    if let C::Join { channel, .. } = &packet {
        if state.catalog.passwords.get(channel) != verified.as_ref() {
            return Err(Failure::Authentication);
        }
    }
    state.command(id, packet)
}

fn spacer(name: &str) -> bool {
    ["[cspacer", "[lspacer", "[rspacer", "[*spacer", "[spacer"]
        .iter()
        .any(|tag| name.starts_with(tag))
}

impl State {
    fn check_edit(&self, id: u32, ch: &Channel, create: bool) -> Result {
        if self.catalog.channels.contains_key(&ch.id) == create {
            return Err(Failure::Conflict);
        }
        if create && self.catalog.channels.len() >= 1024 {
            return Err(Failure::Full);
        }
        if !create {
            require(self.allowed(id, P::ChannelModify, Some(ch.id), None))?;
        }
        require(self.allowed(id, P::ChannelModify, ch.parent, None))?;
        if ch.id == LOBBY
            && (ch.parent.is_some()
                || ch.lifetime != Lifetime::Permanent
                || spacer(&ch.name)
                || ch.slots.is_some()
                || ch.thresholds.needed_power(P::Join) > 0)
        {
            return Err(Failure::Invalid);
        }
        let mut parent = ch.parent;
        while let Some(p) = parent {
            if p == ch.id {
                return Err(Failure::Conflict);
            }
            let ancestor = self.catalog.channels.get(&p).ok_or(Failure::NotFound)?;
            if (ancestor.lifetime != Lifetime::Permanent && ch.lifetime == Lifetime::Permanent)
                || (ancestor.lifetime == Lifetime::Temporary && ch.lifetime != Lifetime::Temporary)
            {
                return Err(Failure::Invalid);
            }
            parent = ancestor.parent;
        }
        if !create
            && self.catalog.channels[&ch.id].lifetime != ch.lifetime
            && self
                .catalog
                .channels
                .values()
                .any(|c| c.parent == Some(ch.id))
        {
            return Err(Failure::Conflict);
        }
        if spacer(&ch.name) && self.users.values().any(|u| u.member.channel == ch.id) {
            return Err(Failure::Conflict);
        }
        if self
            .catalog
            .channels
            .get(&ch.id)
            .map(|c| &c.thresholds)
            .cloned()
            .unwrap_or_default()
            != ch.thresholds
        {
            let context = if create { ch.parent } else { Some(ch.id) };
            let actor = self.catalog.powers(
                self.users.get(&id).ok_or(Failure::NotFound)?.member.uid,
                context,
            );
            let limits = context
                .and_then(|c| self.catalog.channels.get(&c))
                .map(|c| &c.thresholds);
            require(actor.can_delegate(&ch.thresholds, limits, &Permissions::default()))?;
        }
        Ok(())
    }

    fn relocate(&mut self, who: u32, room: u32, forced: bool) -> Result {
        let dest = self.catalog.channels.get(&room).ok_or(Failure::NotFound)?;
        let old = self
            .users
            .get(&who)
            .ok_or(Failure::NotFound)?
            .member
            .channel;
        if old == room {
            return Ok(());
        }
        require(!spacer(&dest.name) && (forced || self.allowed(who, P::Join, Some(room), None)))?;
        if dest.slots.is_some_and(|max| {
            self.users
                .values()
                .filter(|u| u.member.channel == room)
                .count()
                >= max as usize
        }) {
            return Err(Failure::Full);
        }
        let user = self.users.get_mut(&who).ok_or(Failure::NotFound)?;
        user.member.channel = room;
        user.member.talk_granted = false;
        user.ignored.remove(&room);
        self.refresh(Some(who));
        self.cleanup(old);
        Ok(())
    }

    fn check_group(&self, id: u32, group: &Group, old: &Permissions) -> Result {
        let uid = self.users.get(&id).ok_or(Failure::NotFound)?.member.uid;
        let context = match group.scope {
            Scope::Server => None,
            Scope::Channel(c) => Some(c),
        };
        let thresholds = context
            .map(|c| {
                self.catalog
                    .channels
                    .get(&c)
                    .map(|ch| &ch.thresholds)
                    .ok_or(Failure::NotFound)
            })
            .transpose()?;
        let actor = self.catalog.powers(uid, context);
        require(
            actor.can_delegate(&group.permissions, thresholds, old)
                && actor.can_delegate(old, thresholds, old),
        )
    }

    fn command(&mut self, id: u32, packet: C) -> Result {
        let me = self.users.get(&id).ok_or(Failure::NotFound)?;
        let uid = me.member.uid;
        let room = me.member.channel;
        let target = |other: &u32| {
            self.users
                .get(other)
                .filter(|_| me.visible.contains(other))
                .ok_or(Failure::NotFound)
        };
        match packet {
            C::Ping(n) => me.send(&S::Pong(n)),
            C::Login { .. } => return Err(Failure::Invalid),
            C::Disconnect => return self.kick(id, "bye"),
            C::SetStatus(status) => {
                self.users
                    .get_mut(&id)
                    .ok_or(Failure::NotFound)?
                    .member
                    .status = status;
                self.refresh(Some(id));
            }
            C::Rename(name) => {
                self.users
                    .get_mut(&id)
                    .ok_or(Failure::NotFound)?
                    .member
                    .nick = name;
                self.refresh(Some(id));
            }
            C::UsePrivilegeKey(token) => {
                let hash = blake3::hash(token.as_bytes());
                if !self.catalog.keys.contains_key(hash.as_bytes()) {
                    return Err(Failure::Authentication);
                }
                let mut next = self.catalog.clone();
                let group = next
                    .keys
                    .remove(hash.as_bytes())
                    .ok_or(Failure::Authentication)?;
                next.set_group(uid, group, true)?;
                self.commit(next)?;
                self.log(format!("group {group} granted to {uid}"));
            }
            C::Join { channel, .. } => self.relocate(id, channel, false)?,
            C::Subscribe(c, enable) => {
                require(
                    self.catalog.channels.contains_key(&c)
                        && (!enable || self.allowed(id, P::Subscribe, Some(c), None)),
                )?;
                let user = self.users.get_mut(&id).ok_or(Failure::NotFound)?;
                if enable {
                    user.ignored.remove(&c);
                } else {
                    user.ignored.insert(c);
                }
                self.refresh(Some(id));
            }
            C::SaveChannel {
                create,
                mut channel,
                password,
            } => {
                self.check_edit(id, &channel, create)?;
                let mut next = self.catalog.clone();
                match password {
                    PasswordChange::Set(hash) if channel.id != LOBBY => {
                        next.passwords.insert(channel.id, hash);
                    }
                    PasswordChange::Set(_) => return Err(Failure::Invalid),
                    PasswordChange::Remove => {
                        next.passwords.remove(&channel.id);
                    }
                    PasswordChange::Keep => (),
                }
                channel.locked = next.passwords.contains_key(&channel.id);
                let c = channel.id;
                let enter = channel.lifetime == Lifetime::Temporary
                    && !self.users.values().any(|u| u.member.channel == c);
                if enter {
                    require(
                        !spacer(&channel.name)
                            && self.catalog.powers(uid, Some(c)).allows(
                                P::Join,
                                Some(&channel.thresholds),
                                None,
                            ),
                    )?;
                }
                next.channels.insert(c, channel);
                self.commit(next)?;
                if enter {
                    self.relocate(id, c, false)?;
                }
            }
            C::DeleteChannel(c) => {
                require(self.allowed(id, P::ChannelModify, Some(c), None))?;
                self.remove_channel(c)?;
            }
            C::Move(other, dest) => {
                let m = &target(&other)?.member;
                for c in [m.channel, dest] {
                    require(self.allowed(id, P::Move, Some(c), Some(m.uid)))?;
                }
                self.relocate(other, dest, true)?;
            }
            C::GrantTalk(other, enabled) => {
                let m = &target(&other)?.member;
                require(self.allowed(id, P::GrantTalkPower, Some(m.channel), Some(m.uid)))?;
                self.users
                    .get_mut(&other)
                    .ok_or(Failure::NotFound)?
                    .member
                    .talk_granted = enabled;
                self.refresh(Some(other));
            }
            C::Kick {
                session,
                scope,
                reason,
            } => {
                let m = &target(&session)?.member;
                match scope {
                    Scope::Server => {
                        require(self.allowed(id, P::KickServer, None, Some(m.uid)))?;
                        self.kick(session, &reason)?;
                    }
                    Scope::Channel(c) => {
                        require(
                            c != LOBBY
                                && m.channel == c
                                && self.allowed(id, P::KickChannel, Some(c), Some(m.uid)),
                        )?;
                        self.relocate(session, LOBBY, true)?;
                        if let Some(u) = self.users.get(&session) {
                            u.send(&S::Log(reason));
                        }
                    }
                }
            }
            C::Ban(ban) => {
                require(self.allowed(id, P::Ban, None, None))?;
                if let BanTarget::User(u) | BanTarget::Both(u, _) = ban.target {
                    require(self.allowed(id, P::Ban, None, Some(u)))?;
                }
                if let BanTarget::Ip(ip) | BanTarget::Both(_, ip) = ban.target {
                    for u in self.users.values().filter(|u| {
                        u.conn.remote_address().ip().to_canonical() == ip.to_canonical()
                    }) {
                        require(self.allowed(id, P::Ban, None, Some(u.member.uid)))?;
                    }
                }
                self.ban(ban)?;
            }
            C::Unban(n) => {
                require(self.allowed(id, P::Ban, None, None))?;
                let mut next = self.catalog.clone();
                next.bans.remove(&n).ok_or(Failure::NotFound)?;
                self.commit(next)?;
            }
            C::ListBans => {
                require(self.allowed(id, P::Ban, None, None))?;
                for (&n, b) in &self.catalog.bans {
                    if b.expires_unix_s.is_none_or(|t| t > now_ms() / 1000) {
                        me.send(&S::BanEntry(n, b.clone()));
                    }
                }
                me.send(&S::BansEnd);
            }
            C::SaveGroup(group) => {
                let old = self.catalog.groups.get(&group.id);
                require(group.id != ADMIN && old.is_none_or(|g| g.scope == group.scope))?;
                if old.is_none() && self.catalog.groups.len() >= 256 {
                    return Err(Failure::Full);
                }
                let existing = old.map(|g| g.permissions.clone()).unwrap_or_default();
                self.check_group(id, &group, &existing)?;
                if group.id == GUEST {
                    require(group.permissions.allows(P::Join, None, None))?;
                }
                let mut next = self.catalog.clone();
                next.groups.insert(group.id, group);
                self.commit(next)?;
            }
            C::DeleteGroup(g) => {
                require(g != ADMIN && g != GUEST)?;
                let group = self.catalog.groups.get(&g).ok_or(Failure::NotFound)?;
                self.check_group(id, group, &group.permissions)?;
                let mut next = self.catalog.clone();
                next.remove_group(g);
                self.commit(next)?;
            }
            C::SetMembership {
                uid: other,
                group,
                enabled,
            } => {
                let g = self.catalog.groups.get(&group).ok_or(Failure::NotFound)?;
                self.check_group(id, g, &g.permissions)?;
                let context = match g.scope {
                    Scope::Server => None,
                    Scope::Channel(c) => Some(c),
                };
                require(self.allowed(id, P::PermissionsModify, context, Some(other)))?;
                let mut next = self.catalog.clone();
                next.set_group(other, group, enabled)?;
                self.commit(next)?;
            }
            C::WhisperList { id: list, targets } => {
                let user = self.users.get_mut(&id).ok_or(Failure::NotFound)?;
                if targets.is_empty() {
                    user.whispers.remove(&list);
                } else {
                    if user.whispers.len() >= 16 && !user.whispers.contains_key(&list) {
                        return Err(Failure::Full);
                    }
                    user.whispers.insert(list, targets);
                }
                self.router.publish(self);
            }
            C::Message(chat, text) => {
                let to = match chat {
                    Chat::Channel(c) => {
                        require(c == room)?;
                        None
                    }
                    Chat::Private(other) => {
                        require(target(&other)?.visible.contains(&id))?;
                        Some(other)
                    }
                    Chat::Server => None,
                };
                let event = S::Message {
                    sender: id,
                    chat: chat.clone(),
                    text,
                    unix_ms: now_ms(),
                };
                for (&n, u) in &self.users {
                    if n == id
                        || (u.visible.contains(&id)
                            && match chat {
                                Chat::Channel(c) => u.member.channel == c,
                                Chat::Server => true,
                                Chat::Private(_) => Some(n) == to,
                            })
                    {
                        u.send(&event);
                    }
                }
            }
            C::Poke(other, msg) => {
                let u = target(&other)?;
                require(
                    u.visible.contains(&id)
                        && self.allowed(id, P::Poke, Some(u.member.channel), Some(u.member.uid)),
                )?;
                u.send(&S::Poke(id, msg));
            }
            C::ListFiles(c) => {
                for p in files::list(self, id, c)? {
                    me.send(&p);
                }
            }
            C::DeleteFile(c, file) => files::delete(self, id, c, file)?,
            C::Inspect(other) => {
                let u = target(&other)?;
                me.send(&S::Info(
                    u.info(self.catalog.channels[&u.member.channel].bitrate_kbps),
                ));
            }
        }
        Ok(())
    }
}
