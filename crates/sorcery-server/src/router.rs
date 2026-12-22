//! Readers only take an immutable snapshot. The Bytes payload is shared by
//! Quinn's outbound queues; neither SQLite nor the control mutex is on this path.
use crate::{State, User};
use arc_swap::ArcSwap;
use bytes::Bytes;
use sorcery_proto::{
    packets::WhisperTarget,
    permissions::Permission,
    voice::{self, Route},
};
use std::{collections::HashMap, sync::Arc};

#[derive(Default)]
pub(crate) struct Router(ArcSwap<Table>);

#[derive(Default)]
struct Table {
    rooms: HashMap<u32, Vec<(u32, quinn::Connection)>>,
    senders: HashMap<u32, Sender>,
}

struct Sender {
    channel: u32,
    whispers: HashMap<u32, Vec<quinn::Connection>>,
}

fn matches(target: &WhisperTarget, user: &User) -> bool {
    let m = &user.member;
    match target {
        WhisperTarget::Channel(id) => *id == m.channel,
        WhisperTarget::User(uid) => *uid == m.uid,
        WhisperTarget::Group(id) => m.groups.contains(id),
    }
}

impl Router {
    pub fn publish(&self, state: &State) {
        let mut table = Table::default();
        for (&id, user) in &state.users {
            let m = &user.member;
            if m.status.deafened {
                continue;
            }
            table
                .rooms
                .entry(m.channel)
                .or_default()
                .push((id, user.conn.clone()));
            if m.status.muted
                || m.status.away
                || !(m.talk_granted || state.allowed(id, Permission::Talk, Some(m.channel), None))
            {
                continue;
            }
            let mut sender = Sender {
                channel: m.channel,
                whispers: HashMap::new(),
            };
            for (&list, targets) in &user.whispers {
                let recipients = state
                    .users
                    .iter()
                    .filter(|(other, u)| {
                        let dest = u.member.channel;
                        **other != id
                            && !u.member.status.deafened
                            && user.visible.contains(other)
                            && u.visible.contains(&id)
                            && (dest == m.channel
                                || (!state.catalog.channels[&dest].locked
                                    && state.allowed(id, Permission::Talk, Some(dest), None)
                                    && state.allowed(id, Permission::Join, Some(dest), None)))
                            && targets.iter().any(|t| matches(t, u))
                    })
                    .map(|(_, u)| u.conn.clone())
                    .collect();
                sender.whispers.insert(list, recipients);
            }
            table.senders.insert(id, sender);
        }
        self.0.store(Arc::new(table));
    }

    pub fn route(&self, id: u32, data: Bytes) -> Option<u32> {
        let (header, _) = voice::parse_from(&data, id).ok()?;
        let table = self.0.load();
        let sender = table.senders.get(&id)?;
        match header.route {
            Route::Channel(room) if room == sender.channel => {
                for (other, conn) in table.rooms.get(&room)? {
                    if *other != id {
                        let _ = conn.send_datagram(data.clone());
                    }
                }
            }
            Route::Whisper(list) => {
                for conn in sender.whispers.get(&list)? {
                    let _ = conn.send_datagram(data.clone());
                }
            }
            _ => return None,
        }
        Some(header.sequence)
    }
}
