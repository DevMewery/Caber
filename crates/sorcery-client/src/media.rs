use crate::session::{Event, Session};
use anyhow::{Result, bail};
use sorcery_audio::{
    dsp::Activation,
    engine::{Controls, OpusFrame, Peer},
    mixer::Level,
    sound::Sound,
    worker::{AudioPort, Command, Incoming},
};
use sorcery_proto::{
    identity::Uid,
    packets::{Profile, ServerPacket as S},
    voice::Route,
};
use std::collections::{HashMap, VecDeque};

#[derive(PartialEq)]
struct Target {
    generation: u64,
    route: Route,
    channel: u32,
    profile: Profile,
    rate: u16,
    cap: usize,
    controls: Controls,
}

/// One duplex port for all connections. Inactive servers can play audio, but
/// only the active generation may drain the microphone.
pub struct Media {
    port: AudioPort,
    token: u64,
    target: Option<Target>,
    queue: VecDeque<Command>,
    applied: Controls,
    pub controls: Controls,
    pub whisper: Option<u32>,
    pub levels: HashMap<Uid, Level>,
    pub last_sent: Option<std::time::Instant>,
}

impl Media {
    pub fn new(port: AudioPort) -> Self {
        let mut controls = Controls::default();
        controls.capture.activation = Activation::PushToTalk;
        Self {
            port,
            token: 0,
            target: None,
            queue: VecDeque::new(),
            applied: Controls::default(),
            controls,
            whisper: None,
            levels: Default::default(),
            last_sent: None,
        }
    }
    pub fn metrics(&self) -> (f32, u64, u64) {
        (self.port.dbfs(), self.port.errors(), self.port.dropped())
    }
    fn flush(&mut self) {
        while let Some(c) = self.queue.pop_front() {
            if let Err(c) = self.port.command(c) {
                self.queue.push_front(c);
                break;
            }
        }
    }
    fn push(&mut self, command: Command) -> Result<()> {
        self.flush();
        if self.queue.len() >= 4096 {
            self.target = None;
            bail!("Переполнение очереди DSP");
        }
        self.queue.push_back(command);
        self.flush();
        Ok(())
    }
    pub fn volume(&mut self, uid: Uid, level: Level) -> Result<()> {
        self.levels.insert(uid, level);
        self.push(Command::Volume(uid, level))
    }
    pub fn play(&mut self, sound: Sound) -> Result<()> {
        self.push(Command::Play(sound))
    }
    pub fn event(&mut self, session: &Session, event: &Event) -> Result<()> {
        let peer = |id| Peer {
            connection: session.id,
            session: id,
        };
        match event {
            Event::Voice(h, payload, arrival) if !self.controls.deafen => {
                if let Some(member) = session.state.members.get(&h.sender) {
                    self.flush();
                    if self.queue.is_empty() {
                        self.port.receive(Incoming {
                            peer: peer(h.sender),
                            uid: member.uid,
                            sequence: h.sequence,
                            arrival: *arrival,
                            frame: OpusFrame::from_payload(payload)?,
                        });
                    }
                }
            }
            Event::Packet(S::MemberRemoved(id)) => {
                self.push(Command::Remove(peer(*id)))?;
                self.play(Sound::Leave)?;
            }
            Event::Packet(S::Message { sender, .. }) if *sender != session.state.session => {
                self.play(Sound::Message)?
            }
            Event::Packet(S::Poke(..)) => self.play(Sound::Poke)?,
            Event::Packet(S::Rejected(_)) => self.play(Sound::Error)?,
            _ => {}
        }
        Ok(())
    }
    pub fn detach(&mut self, session: &Session) -> Result<()> {
        if self
            .target
            .as_ref()
            .is_some_and(|t| t.generation == session.id)
        {
            self.release()?;
        }
        for &id in session.state.members.keys() {
            self.push(Command::Remove(Peer {
                connection: session.id,
                session: id,
            }))?;
        }
        self.play(Sound::Disconnect)
    }
    pub fn release(&mut self) -> Result<()> {
        self.last_sent = None;
        self.controls.ptt = false;
        self.controls.transmit = None;
        self.target = None;
        self.push(Command::Controls(self.controls))
    }
    fn desired(&self, s: &Session) -> Option<Target> {
        let room = s.state.room()?;
        let me = s.state.me()?;
        let cap = s.mtu();
        if cap < 20
            || me.status.muted
            || me.status.deafened
            || me.status.away
            || self.controls.deafen
            || self.controls.capture.muted
        {
            return None;
        }
        let route = match self.whisper {
            Some(id) if s.has_whisper(id) => Route::Whisper(id),
            Some(_) => return None,
            None => Route::Channel(room.id),
        };
        let mut controls = self.controls;
        controls.transmit = None;
        Some(Target {
            generation: s.id,
            route,
            channel: room.id,
            profile: room.profile.clone(),
            rate: room.bitrate_kbps.min((cap * 8 / 20) as u16),
            cap,
            controls,
        })
    }
    pub fn tick(&mut self, session: &mut Session) -> Result<()> {
        self.flush();
        let next = self.desired(session);
        if next != self.target || self.controls != self.applied {
            self.token = self.token.wrapping_add(1);
            let mut controls = self.controls;
            controls.transmit = None;
            if let Some(t) = &next {
                if self.target.as_ref().is_none_or(|old| {
                    old.profile != t.profile || old.rate != t.rate || old.cap != t.cap
                }) {
                    self.push(Command::Codec {
                        profile: t.profile.clone(),
                        bitrate_kbps: t.rate,
                        max_bytes: t.cap,
                    })?;
                }
                if !controls.monitor {
                    controls.transmit = Some(self.token);
                }
            }
            self.push(Command::Controls(controls))?;
            self.applied = self.controls;
            self.target = next;
        }
        if let Some(t) = &self.target {
            while let Some(packet) = self.port.next_frame(self.token) {
                session.transmit(t.route, packet.frame.payload())?;
                self.last_sent = Some(std::time::Instant::now());
            }
        }
        Ok(())
    }
}
