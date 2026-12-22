use std::{
    fs,
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use quinn::{ClientConfig, Connection, Endpoint, RecvStream, SendStream};
use sorcery_proto::{
    admin::{AdminKey, Command, Reply},
    identity::{Identity, TLS_EXPORTER_LABEL},
    packets::{
        Ban, BanTarget, Channel, Chat, ClientPacket, Failure, Lifetime, PasswordChange, Profile,
        Scope, ServerPacket, SessionId, Transfer, WhisperTarget,
    },
    permissions::{Permission, Permissions},
    voice::{self, Route, VoiceHeader},
};
use sorcery_server::{
    ADMIN, LOBBY, Server, admin,
    storage::{self, Config, Preset},
    wire,
};
use tokio::time::timeout;

struct Client {
    connection: Connection,
    send: SendStream,
    recv: RecvStream,
    session: SessionId,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_releases_the_profile_and_udp_port() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let mut config = Config {
        bind: Ipv4Addr::LOCALHOST.into(),
        ..Default::default()
    };
    config.settings.port = 0;
    storage::init(root, config.clone(), Preset::Empty, None)?;
    let secret = fs::read(root.join("admin.key"))?;
    let key = AdminKey::new(secret.as_slice().try_into()?);
    let first = Server::bind(root).await?;
    let addr = first.addr();
    let admin_addr = first.admin_addr();
    let running = tokio::spawn(first.run());
    config.settings.port = addr.port();
    config.settings.name = "Restarted".into();
    assert!(matches!(
        admin::request(
            admin_addr,
            &key,
            &Command::Configure(
                config.settings,
                sorcery_proto::packets::PasswordChange::Keep
            )
        )
        .await?,
        Reply::Ok
    ));
    assert!(matches!(
        admin::request(admin_addr, &key, &Command::Restart).await?,
        Reply::Ok
    ));
    assert!(timeout(Duration::from_secs(5), running).await???);
    let second = Server::bind(root).await?;
    assert_eq!(second.addr(), addr);
    assert_eq!(storage::load_config(root)?.settings.name, "Restarted");
    drop(second);
    assert!(!root.join("admin.addr").exists());
    Ok(())
}

impl Client {
    async fn login(endpoint: &Endpoint, addr: SocketAddr, nick: &str) -> Result<Self> {
        let connection = endpoint.connect(addr, "localhost")?.await?;
        let (mut send, mut recv) = connection.open_bi().await?;
        // QUIC exposes the stream to the peer only after the first write.
        wire::write(&mut send, &ClientPacket::Ping(0)).await?;
        let ServerPacket::Challenge(challenge) = wire::read::<ServerPacket>(&mut recv).await?
        else {
            bail!("expected a challenge for {nick}");
        };
        let mut exporter = [0; 32];
        connection
            .export_keying_material(&mut exporter, TLS_EXPORTER_LABEL, b"")
            .map_err(|_| anyhow!("TLS exporter failed for {nick}"))?;
        let login = ClientPacket::Login {
            proof: Identity::generate().sign_challenge(&challenge, &exporter),
            nick: nick.into(),
            os: "integration-test".into(),
            password: None,
        };
        wire::write(&mut send, &login).await?;
        let ServerPacket::Welcome { session, .. } = wire::read::<ServerPacket>(&mut recv).await?
        else {
            bail!("expected Welcome for {nick}");
        };
        loop {
            match wire::read::<ServerPacket>(&mut recv).await? {
                ServerPacket::SnapshotEnd => break,
                ServerPacket::ChannelUpdated(_)
                | ServerPacket::GroupUpdated(_)
                | ServerPacket::MemberUpdated(_) => {}
                _ => bail!("unexpected packet in snapshot for {nick}"),
            }
        }
        Ok(Self {
            connection,
            send,
            recv,
            session,
        })
    }

    async fn command(&mut self, packet: ClientPacket, expected: Result<(), Failure>) -> Result<()> {
        wire::write(&mut self.send, &packet).await?;
        // Membership broadcasts and chat echoes can precede the command reply.
        let actual = loop {
            match wire::read::<ServerPacket>(&mut self.recv).await? {
                ServerPacket::Accepted => break Ok(()),
                ServerPacket::Rejected(reason) => break Err(reason),
                ServerPacket::Disconnected(reason) => bail!("disconnected: {reason}"),
                _ => {}
            }
        };
        assert_eq!(actual, expected);
        Ok(())
    }
}

async fn file_round_trip(guest: &Connection) -> Result<()> {
    let data = b"\x00SorceryVoice\xff\n";
    let upload = Transfer::Upload {
        channel: LOBBY,
        name: "test.bin".into(),
        size: data.len() as u64,
        blake3: *blake3::hash(data).as_bytes(),
    };
    let (mut send, mut recv) = guest.open_bi().await?;
    send.set_priority(-1)?;
    wire::write(&mut send, &upload).await?;
    let reply = wire::read::<Transfer>(&mut recv).await?;
    let Transfer::Ready(info) = reply else {
        bail!("upload not ready: {reply:?}");
    };
    assert_eq!(info.name, "test.bin");
    assert_eq!(info.size, data.len() as u64);
    assert_eq!(info.blake3, *blake3::hash(data).as_bytes());
    send.write_all(data).await?;
    send.finish()?;
    assert_eq!(wire::read::<Transfer>(&mut recv).await?, Transfer::Complete);

    let (mut send, mut recv) = guest.open_bi().await?;
    send.set_priority(-1)?;
    let download = Transfer::Download {
        channel: LOBBY,
        file: info.id,
    };
    wire::write(&mut send, &download).await?;
    assert_eq!(
        wire::read::<Transfer>(&mut recv).await?,
        Transfer::Ready(info.clone())
    );
    let mut received = vec![0; data.len()];
    recv.read_exact(&mut received).await?;
    assert_eq!(received.as_slice(), data);
    assert_eq!(blake3::hash(&received).as_bytes(), &info.blake3);
    wire::write(&mut send, &Transfer::Complete).await?;
    send.finish()?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_quic_clients_and_admin_shutdown() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut config = Config {
        bind: Ipv4Addr::LOCALHOST.into(),
        admin_port: 0,
        ..Config::default()
    };
    config.settings.port = 0;
    let first_key = storage::init(root.path(), config, Preset::Friends, None)?;
    let secret = fs::read(root.path().join("admin.key"))?;
    let key = AdminKey::new(secret.as_slice().try_into()?);
    let mut roots = rustls::RootCertStore::empty();
    roots.add(fs::read(root.path().join("cert.der"))?.into())?;
    let mut endpoint = wire::endpoint((Ipv4Addr::LOCALHOST, 0).into(), None)?;
    endpoint.set_default_client_config(ClientConfig::with_root_certificates(Arc::new(roots))?);

    let server = Server::bind(root.path()).await?;
    let addr = server.addr();
    let admin_addr = server.admin_addr();
    let running = tokio::spawn(async move { server.run().await });
    timeout(Duration::from_secs(20), async {
        let mut owner = Client::login(&endpoint, addr, "Owner").await?;
        owner
            .command(ClientPacket::UsePrivilegeKey(first_key.clone()), Ok(()))
            .await?;
        let mut guest = Client::login(&endpoint, addr, "Guest").await?;
        guest
            .command(
                ClientPacket::UsePrivilegeKey(first_key),
                Err(Failure::Authentication),
            )
            .await?;
        assert_ne!(guest.session, owner.session);
        guest
            .command(
                ClientPacket::Kick {
                    session: owner.session,
                    scope: Scope::Server,
                    reason: "permission check".into(),
                },
                Err(Failure::Denied),
            )
            .await?;

        let Reply::Status(stats) = admin::request(admin_addr, &key, &Command::Status).await? else {
            bail!("expected admin status");
        };
        assert_eq!(stats.online.len(), 2);
        for client in [&owner, &guest] {
            let member = stats
                .online
                .iter()
                .find(|m| m.session == client.session)
                .context("missing live session")?;
            assert_eq!(member.channel, LOBBY);
            assert_eq!(
                member.groups.contains(&ADMIN),
                client.session == owner.session
            );
        }

        let header = VoiceHeader {
            sender: guest.session,
            sequence: 42,
            route: Route::Channel(LOBBY),
        };
        let mut frame = vec![0; voice::HEADER_LEN];
        header.write(&mut frame)?;
        let silence = [0xf8, 0xff, 0xfe];
        frame.extend_from_slice(&silence);
        guest.connection.send_datagram(frame.into())?;
        let relayed = timeout(Duration::from_secs(3), owner.connection.read_datagram())
            .await
            .context("no voice datagram in lobby")??;
        assert_eq!(
            voice::parse_from(&relayed, guest.session)?,
            (header, silence.as_slice())
        );

        let text = "Привет из лобби!";
        guest
            .command(
                ClientPacket::Message(Chat::Channel(LOBBY), text.into()),
                Ok(()),
            )
            .await?;
        loop {
            if let ServerPacket::Message {
                sender,
                chat,
                text: received,
                ..
            } = wire::read::<ServerPacket>(&mut owner.recv).await?
            {
                assert_eq!(sender, guest.session);
                assert_eq!(chat, Chat::Channel(LOBBY));
                assert_eq!(received, text);
                break;
            }
        }
        file_round_trip(&guest.connection).await?;
        let guest_uid = stats
            .online
            .iter()
            .find(|m| m.session == guest.session)
            .unwrap()
            .uid;
        guest
            .command(
                ClientPacket::WhisperList {
                    id: 7,
                    targets: vec![WhisperTarget::Group(ADMIN)],
                },
                Ok(()),
            )
            .await?;
        let mut whisper = relayed.to_vec();
        VoiceHeader {
            route: Route::Whisper(7),
            sequence: 43,
            ..header
        }
        .write(&mut whisper)?;
        guest.connection.send_datagram(whisper.clone().into())?;
        assert_eq!(
            owner.connection.read_datagram().await?.as_ref(),
            whisper.as_slice()
        );

        let mut thresholds = Permissions::default();
        thresholds.set_needed_power(Permission::Talk, 40);
        let room = Channel {
            id: 100,
            parent: Some(LOBBY),
            order: 0,
            name: "Moderated".into(),
            topic: String::new(),
            lifetime: Lifetime::Temporary,
            locked: false,
            slots: Some(2),
            profile: Profile::Voice,
            bitrate_kbps: 32,
            thresholds,
        };
        owner
            .command(
                ClientPacket::SaveChannel {
                    create: true,
                    channel: room,
                    password: PasswordChange::Set("test-room".into()),
                },
                Ok(()),
            )
            .await?;
        guest
            .command(
                ClientPacket::Join {
                    channel: 100,
                    password: None,
                },
                Err(Failure::Authentication),
            )
            .await?;
        guest
            .command(
                ClientPacket::Join {
                    channel: 100,
                    password: Some("test-room".into()),
                },
                Ok(()),
            )
            .await?;
        VoiceHeader {
            route: Route::Channel(100),
            sequence: 44,
            ..header
        }
        .write(&mut whisper)?;
        guest.connection.send_datagram(whisper.clone().into())?;
        assert!(
            timeout(Duration::from_millis(150), owner.connection.read_datagram())
                .await
                .is_err()
        );
        owner
            .command(ClientPacket::GrantTalk(guest.session, true), Ok(()))
            .await?;
        VoiceHeader {
            route: Route::Channel(100),
            sequence: 45,
            ..header
        }
        .write(&mut whisper)?;
        guest.connection.send_datagram(whisper.clone().into())?;
        assert_eq!(
            owner.connection.read_datagram().await?.as_ref(),
            whisper.as_slice()
        );
        owner
            .command(
                ClientPacket::Ban(Ban {
                    target: BanTarget::User(guest_uid),
                    expires_unix_s: None,
                    reason: "test".into(),
                }),
                Ok(()),
            )
            .await?;
        guest.connection.closed().await;
        owner
            .command(
                ClientPacket::Join {
                    channel: LOBBY,
                    password: None,
                },
                Ok(()),
            )
            .await?;
        owner
            .command(
                ClientPacket::Join {
                    channel: 100,
                    password: None,
                },
                Err(Failure::NotFound),
            )
            .await?;
        let Reply::BackupReady { snapshot_id } =
            admin::request(admin_addr, &key, &Command::PrepareBackup).await?
        else {
            bail!("snapshot failed");
        };
        let snapshot = root.path().join("snapshots").join(snapshot_id.to_string());
        let (_, catalog) = storage::Store::open(&snapshot)?;
        assert!(catalog.banned(guest_uid, Ipv4Addr::LOCALHOST.into()));
        assert!(!catalog.channels.contains_key(&100));
        assert_eq!(catalog.files.len(), 1);
        assert!(catalog.keys.is_empty());
        assert!(matches!(
            admin::request(admin_addr, &key, &Command::Shutdown).await?,
            Reply::Ok
        ));
        assert!(!running.await??, "shutdown requested a restart");
        Ok::<(), anyhow::Error>(())
    })
    .await
    .context("live QUIC scenario timed out")?
}
