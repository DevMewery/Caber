use crate::{
    media::Media,
    profile::Bookmark,
    session::{Event, Refused, Session},
};
use anyhow::{Context, Result, ensure};
use sorcery_audio::sound::Sound;
use sorcery_proto::{
    identity::Identity,
    packets::{ClientPacket, Status},
};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::task::JoinSet;

pub enum Update {
    Connected,
    Activity(Event),
    Offline { message: String, retrying: bool },
}

struct Login {
    server: Bookmark,
    password: Option<String>,
    attempt: u8,
}
pub struct Hub {
    pub sessions: BTreeMap<u64, Session>,
    pub active: Option<u64>,
    pub media: Option<Media>,
    pub status: Status,
    pub untrusted: BTreeMap<u64, String>,
    logins: BTreeMap<u64, Login>,
    connecting: JoinSet<(u64, Result<Session>)>,
    closing: JoinSet<()>,
    next_id: u64,
    identity: Arc<Identity>,
    preferred: Option<u64>,
}
impl Hub {
    pub fn new(id: Identity, media: Option<Media>) -> Self {
        Self {
            identity: Arc::new(id),
            media,
            preferred: None,
            active: None,
            sessions: BTreeMap::new(),
            status: Status::default(),
            untrusted: BTreeMap::new(),
            logins: BTreeMap::new(),
            connecting: JoinSet::new(),
            closing: JoinSet::new(),
            next_id: 0,
        }
    }
    pub fn set_identity(&mut self, identity: Identity) -> Result<()> {
        ensure!(
            self.logins.is_empty(),
            "Сначала отключитесь от всех серверов"
        );
        self.identity = Arc::new(identity);
        Ok(())
    }
    pub fn add(&mut self, server: Bookmark, password: Option<String>) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        if self.preferred.is_none() {
            self.preferred = Some(id);
        }
        self.logins.insert(
            id,
            Login {
                server,
                password,
                attempt: 0,
            },
        );
        self.schedule(id);
        id
    }
    fn schedule(&mut self, id: u64) {
        let Some(login) = self.logins.get_mut(&id) else {
            return;
        };
        let server = login.server.clone();
        let password = login.password.clone();
        let identity = self.identity.clone();
        let attempt = login.attempt;
        login.attempt = attempt.saturating_add(1);
        self.connecting.spawn(async move {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_secs((1u64 << (attempt - 1).min(5)).min(30)))
                    .await;
            }
            let result = Session::connect(&server, &identity, password).await;
            (id, result)
        });
    }
    pub fn current(&mut self) -> Result<&mut Session> {
        self.active
            .and_then(|id| self.sessions.get_mut(&id))
            .context("Нет активного сервера")
    }
    pub fn select(&mut self, id: u64) -> Result<()> {
        ensure!(self.sessions.contains_key(&id), "Сервер не подключён");
        self.focus(id)
    }
    /// Browsing a disconnected tab must never leave another microphone active.
    pub fn focus(&mut self, id: u64) -> Result<()> {
        if let Some(m) = &mut self.media {
            m.release()?;
            m.whisper = None;
        }
        self.active = self.sessions.contains_key(&id).then_some(id);
        self.preferred = Some(id);
        Ok(())
    }
    pub fn remove(&mut self, id: u64) -> Result<()> {
        self.untrusted.remove(&id);
        self.logins.remove(&id);
        if self.preferred == Some(id) {
            self.preferred = None;
        }
        if let Some(session) = self.disconnect(id)? {
            while self.closing.try_join_next().is_some() {}
            self.closing.spawn(session.shutdown());
        }
        Ok(())
    }
    pub async fn shutdown(&mut self) {
        if let Some(m) = &mut self.media {
            let _ = m.release();
        }
        self.connecting.shutdown().await;
        self.logins.clear();
        self.active = None;
        self.preferred = None;
        let sessions = std::mem::take(&mut self.sessions);
        futures_util::future::join_all(sessions.into_values().map(Session::shutdown)).await;
        while self.closing.join_next().await.is_some() {}
    }
    fn disconnect(&mut self, id: u64) -> Result<Option<Session>> {
        let session = self.sessions.remove(&id);
        if let (Some(s), Some(m)) = (&session, &mut self.media) {
            m.detach(s)?;
        }
        if self.active == Some(id) {
            self.active = None;
            if let Some(m) = &mut self.media {
                m.release()?;
            }
        }
        Ok(session)
    }
    pub fn pending(&self) -> bool {
        !self.connecting.is_empty()
    }
    pub fn tick(&mut self) -> Result<()> {
        if let (Some(m), Some(s)) = (
            &mut self.media,
            self.active.and_then(|id| self.sessions.get_mut(&id)),
        ) {
            m.tick(s)?;
        }
        Ok(())
    }
    pub fn set_status(&mut self, status: Status) -> Result<()> {
        self.status = status;
        if let Some(m) = &mut self.media {
            m.controls.capture.muted = status.muted || status.away;
            m.controls.deafen = status.deafened;
            m.release()?;
            m.play(if status.muted || status.deafened || status.away {
                Sound::Mute
            } else {
                Sound::Unmute
            })?;
        }
        for session in self.sessions.values_mut() {
            session.command(ClientPacket::SetStatus(status))?;
        }
        Ok(())
    }
    pub async fn next(&mut self) -> Result<(u64, Update)> {
        loop {
            tokio::select! {
                result=self.connecting.join_next(),if !self.connecting.is_empty()=>{
                    let (id,result)=result.context("Нет задачи подключения")??;
                    let Some(login)=self.logins.get_mut(&id) else{continue};
                    match result{
                        Ok(mut session)=>{
                            login.attempt=0;
                            if self.status!=Status::default(){session.command(ClientPacket::SetStatus(self.status))?;}
                            self.sessions.insert(id,session);
                            if self.preferred==Some(id){self.active=Some(id);}
                            if let Some(m)=&mut self.media{m.play(Sound::Connect)?;}
                            return Ok((id,Update::Connected));
                        }
                        Err(e)=>{
                            if let Some(pin)=e.downcast_ref::<crate::session::CertificateMismatch>() {
                                self.untrusted.insert(id,pin.0.clone());
                            }
                            let retrying=!e.is::<Refused>()&&login.attempt<=8;
                            if retrying{self.schedule(id);}else{self.logins.remove(&id);}
                            return Ok((id,Update::Offline{message:format!("{e:#}"),retrying}));
                        }
                    }
                }
                (id,result)=activity(&mut self.sessions),if !self.sessions.is_empty()=>{
                    let (message,retrying)=match result{
                        Ok(Event::Closed{reason,retry})=>(reason,retry),
                        Err(e)=>(format!("{e:#}"),false),
                        Ok(event)=>{
                            if let Some(m)=&mut self.media{m.event(&self.sessions[&id],&event)?;}
                            return Ok((id,Update::Activity(event)));
                        }
                    };
                    self.disconnect(id)?;
                    if retrying{
                        if let Some(login)=self.logins.get_mut(&id){login.attempt=1;}
                        self.schedule(id);
                    }else{self.logins.remove(&id);}
                    return Ok((id,Update::Offline{message,retrying}));
                }
                else=>return std::future::pending().await,
            }
        }
    }
}

async fn activity(sessions: &mut BTreeMap<u64, Session>) -> (u64, Result<Event>) {
    if sessions.len() == 1 {
        if let Some((&id, s)) = sessions.iter_mut().next() {
            return (id, s.next().await);
        }
    }
    let tasks = sessions
        .iter_mut()
        .map(|(&id, s)| Box::pin(async move { (id, s.next().await) }));
    futures_util::future::select_all(tasks).await.0
}
