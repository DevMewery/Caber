use anyhow::{Context, Result, bail};
use caber_audio::{
    FRAME_SAMPLES,
    dsp::{Activation, CaptureSettings},
    engine::{Controls, Engine, Peer},
};
use caber_client::{
    hub::{Hub, Update},
    profile::{self, Bookmark},
    session::{Event, Refused, Session},
};
use caber_proto::{
    admin::{AdminKey, Command, Reply},
    identity::Identity,
    packets::{Chat, ClientPacket as C, Profile, ServerPacket as S, WhisperTarget},
    voice::Route,
};
use caber_server::{
    Server, admin,
    storage::{self, Config, Preset},
};
use std::{fs, net::Ipv4Addr, time::Duration};
use tokio::time::timeout;

async fn accepted(s: &mut Session) -> Result<()> {
    loop {
        match s.next().await? {
            Event::Packet(S::Accepted) => return Ok(()),
            Event::Packet(S::Rejected(e)) => bail!("command: {e:?}"),
            Event::Closed { reason, .. } => bail!("{reason}"),
            _ => {}
        }
    }
}
async fn setup(
    dir: &std::path::Path,
    password: Option<&str>,
) -> Result<(Server, Bookmark, AdminKey, String)> {
    let mut cfg = Config {
        bind: Ipv4Addr::LOCALHOST.into(),
        ..Default::default()
    };
    cfg.settings.port = 0;
    let key = storage::init(dir, cfg, Preset::Friends, password)?;
    let server = Server::bind(dir).await?;
    let b = Bookmark {
        address: server.addr().to_string(),
        nick: "Alpha".into(),
        fingerprint: profile::fingerprint(&dir.join("cert.der"))?,
        protocol: profile::Protocol::Caber,
    };
    let ipc = AdminKey::new(fs::read(dir.join("admin.key"))?.as_slice().try_into()?);
    Ok((server, b, ipc, key))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pin_auth_chat_opus_whisper_file_and_kick() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (server, b, ipc, key) = setup(dir.path(), Some("secret")).await?;
    let addr = server.admin_addr();
    let task = tokio::spawn(server.run());
    timeout(Duration::from_secs(30), async {
        let id = Identity::generate();
        let mut wrong = b.clone();
        wrong.fingerprint.clear();
        let err = Session::connect(&wrong, &id, None)
            .await
            .err()
            .context("missing pin accepted")?;
        assert!(err.is::<Refused>() && err.to_string().contains(&b.fingerprint));
        assert_eq!(
            err.downcast_ref::<caber_client::session::CertificateMismatch>()
                .map(|v| &v.0),
            Some(&b.fingerprint)
        );
        let err = Session::connect(&b, &id, Some("incorrect".into()))
            .await
            .err()
            .context("bad password accepted")?;
        assert!(err.is::<Refused>());
        let mut a = Session::connect(&b, &id, Some("secret".into())).await?;
        a.command(C::UsePrivilegeKey(key))?;
        accepted(&mut a).await?;
        assert!(a.state.me().context("self")?.groups.contains(&2));
        let mut peer = Session::connect(
            &Bookmark {
                nick: "Beta".into(),
                ..b.clone()
            },
            &Identity::generate(),
            Some("secret".into()),
        )
        .await?;
        let dest = peer.state.session;
        while !a.state.members.contains_key(&dest) {
            a.next().await?;
        }
        a.command(C::Message(Chat::Private(dest), "Hello".into()))?;
        accepted(&mut a).await?;
        while peer.state.history.is_empty() {
            peer.next().await?;
        }
        assert_eq!(peer.state.history[0].2, "Hello");
        a.command(C::WhisperList {
            id: 7,
            targets: vec![WhisperTarget::User(peer.state.me().context("self")?.uid)],
        })?;
        assert!(!a.has_whisper(7));
        accepted(&mut a).await?;
        let mut enc = Engine::new(Profile::Voice, 48)?;
        enc.set_controls(Controls {
            capture: CaptureSettings {
                activation: Activation::Continuous,
                denoise: false,
                ..Default::default()
            },
            transmit: Some(1),
            ..Default::default()
        });
        let mut dec = Engine::new(Profile::Voice, 48)?;
        let mut peak = 0f32;
        for n in 0..10 {
            let mut pcm =
                std::array::from_fn(|i| ((i + n * FRAME_SAMPLES) as f32 * 0.057).sin() * 0.32);
            let (_, packet) = enc.capture(&mut pcm)?.context("no Opus")?;
            let route = if n < 5 {
                Route::Channel(1)
            } else {
                Route::Whisper(7)
            };
            a.transmit(route, packet.payload())?;
            loop {
                if let Event::Voice(h, payload, t) = peer.next().await? {
                    assert_eq!(h.route, route);
                    assert_eq!(h.sequence, n as u32);
                    assert_eq!(payload, packet.payload());
                    dec.receive(
                        Peer {
                            connection: peer.id,
                            session: h.sender,
                        },
                        id.uid(),
                        h.sequence,
                        t,
                        &payload,
                    )?;
                    assert_eq!(dec.render(t, &mut pcm), 0);
                    peak = pcm.iter().fold(peak, |x, y| x.max(y.abs()));
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(peak > 0.01);
        let input = dir.path().join("sample.bin");
        let output = dir.path().join("copy.bin");
        fs::write(&input, vec![77; 135001])?;
        let info = a.transfers().upload(1, &input, |_, _| {}).await?;
        peer.command(C::ListFiles(1))?;
        accepted(&mut peer).await?;
        assert_eq!(peer.state.files[&1], std::slice::from_ref(&info));
        peer.transfers()
            .download(1, &info, &output, |_, _| {})
            .await?;
        assert_eq!(fs::read(input)?, fs::read(&output)?);
        assert!(
            peer.transfers()
                .download(1, &info, &output, |_, _| {})
                .await
                .is_err()
        );
        assert!(matches!(
            admin::request(addr, &ipc, &Command::Kick(dest, "test".into())).await?,
            Reply::Ok
        ));
        loop {
            if let Event::Closed { retry, .. } = peer.next().await? {
                assert!(!retry);
                break;
            }
        }
        assert!(matches!(
            admin::request(addr, &ipc, &Command::Shutdown).await?,
            Reply::Ok
        ));
        task.await??;
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_tabs_and_server_restart() -> Result<()> {
    timeout(Duration::from_secs(15), async {
        let one = tempfile::tempdir()?;
        let two = tempfile::tempdir()?;
        let (a, first, ipc, _) = setup(one.path(), None).await?;
        let (b, second, ipc2, _) = setup(two.path(), None).await?;
        let (addr, addr2, port) = (a.admin_addr(), b.admin_addr(), a.addr().port());
        let task = tokio::spawn(a.run());
        let task2 = tokio::spawn(b.run());
        let mut hub = Hub::new(Identity::generate(), None);
        let x = hub.add(first, None);
        let y = hub.add(second, None);
        while hub.sessions.len() < 2 {
            hub.next().await?;
        }
        hub.focus(u64::MAX)?;
        assert!(hub.active.is_none() && hub.current().is_err());
        assert_eq!(hub.sessions.len(), 2);
        hub.select(x)?;
        let old = hub.current()?.id;
        let mut settings = storage::load_config(one.path())?.settings;
        settings.port = port;
        admin::request(
            addr,
            &ipc,
            &Command::Configure(settings, caber_proto::packets::PasswordChange::Keep),
        )
        .await?;
        admin::request(addr, &ipc, &Command::Restart).await?;
        assert!(task.await??);
        let new = Server::bind(one.path()).await?;
        let addr = new.admin_addr();
        let restarted = tokio::spawn(new.run());
        loop {
            let (id, update) = hub.next().await?;
            if id == x && matches!(update, Update::Connected) {
                break;
            }
        }
        assert_ne!(hub.sessions[&x].id, old);
        hub.select(y)?;
        hub.remove(x)?;
        assert_eq!(hub.sessions.len(), 1);
        let uid = hub.current()?.state.me().context("missing self")?.uid;
        hub.shutdown().await;
        let Reply::Status(stats) = admin::request(addr2, &ipc2, &Command::Status).await? else {
            bail!("missing status")
        };
        assert!(stats.online.iter().all(|member| member.uid != uid));
        admin::request(addr, &ipc, &Command::Shutdown).await?;
        admin::request(addr2, &ipc2, &Command::Shutdown).await?;
        restarted.await??;
        task2.await??;
        Ok::<_, anyhow::Error>(())
    })
    .await?
}
