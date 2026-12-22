use sorcery_proto::{codec::*, packets::*, voice::*};

#[test]
fn v1_ping_has_stable_layout() {
    let ping = ClientPacket::Ping(42);
    let bytes = encode(&ping).unwrap();
    assert_eq!(bytes, b"SV\x01\x01\0\0\0\x02\0*");
    for end in 0..bytes.len() {
        assert!(decode::<ClientPacket>(&bytes[..end]).is_err());
    }
    assert!(decode::<ServerPacket>(&bytes).is_err());
    let mut extra = bytes.clone();
    extra.push(0);
    extra[7] += 1;
    assert!(decode::<ClientPacket>(&extra).is_err());
    let mut pair = bytes.clone();
    pair.extend(&bytes);
    let (first, rest) = take::<ClientPacket>(&pair).unwrap();
    assert!(first == ping && rest == bytes);
}

#[test]
fn reject_before_reading_body() {
    assert!(matches!(
        frame_size::<ClientPacket>(b"SV\x01\x01\xff\xff\xff\xff"),
        Err(Error::Size)
    ));
    assert!(frame_size::<ClientPacket>(b"SV\x02\x01\0\0\0\x02").is_err());
}

#[test]
fn datagram_is_borrowed_and_sender_bound() {
    let header = VoiceHeader {
        sender: 7,
        sequence: u32::MAX,
        route: Route::Whisper(9),
    };
    let mut data = [0; HEADER_LEN + 2];
    data[HEADER_LEN..].copy_from_slice(&[0xf8, 0xff]);
    header.write(&mut data).unwrap();
    let (parsed, body) = parse_from(&data, 7).unwrap();
    assert_eq!(parsed, header);
    assert_eq!(body.as_ptr(), data[HEADER_LEN..].as_ptr());
    assert!(parse_from(&data, 8).is_err());
    for end in 0..=HEADER_LEN {
        assert!(parse(&data[..end]).is_err());
    }
    data[3] = 2;
    assert!(parse(&data).is_err());
}

#[test]
fn validate_on_both_sides_of_the_wire() {
    let invalid = ClientPacket::Rename("x".repeat(129));
    assert!(matches!(encode(&invalid), Err(Error::Field)));
    let raw = postcard::to_allocvec(&invalid).unwrap();
    let mut frame = b"SV\x01\x01".to_vec();
    frame.extend((raw.len() as u32).to_be_bytes());
    frame.extend(raw);
    assert!(matches!(decode::<ClientPacket>(&frame), Err(Error::Field)));
    let transfer = Transfer::Upload {
        channel: 1,
        name: "../secret".into(),
        size: 12,
        blake3: [0; 32],
    };
    assert!(matches!(encode(&transfer), Err(Error::Field)));
    let download = Transfer::Download {
        channel: 5,
        file: u64::MAX,
    };
    assert_eq!(
        decode::<Transfer>(&encode(&download).unwrap()).unwrap(),
        download
    );
}

#[test]
fn channel_layout_and_size_limit() {
    let mut bytes = [0; HEADER_LEN + MAX_OPUS_BYTES + 1];
    let header = VoiceHeader {
        sender: 1,
        sequence: 2,
        route: Route::Channel(3),
    };
    header.write(&mut bytes).unwrap();
    assert_eq!(
        &bytes[..HEADER_LEN],
        b"SV\x01\0\0\0\0\x01\0\0\0\x02\0\0\0\x03"
    );
    assert_eq!(parse(&bytes), Err(VoiceError::Size));
    assert_eq!(parse(&bytes[..bytes.len() - 1]).unwrap().0, header);
}

#[test]
fn app_paths_are_private_and_idempotent() -> std::io::Result<()> {
    use sorcery_proto::{identity::Identity, paths::Paths};
    use std::fs;
    let app = Paths::discover()?;
    let name = if cfg!(windows) {
        "SorceryVoice"
    } else {
        "sorceryvoice"
    };
    assert!(app.config.ends_with(name) && app.data.ends_with(name));
    let root = std::env::temp_dir().join(Identity::generate().uid().to_string());
    let dirs = Paths {
        config: root.join("config"),
        data: root.join("data"),
    };
    dirs.create()?;
    dirs.create()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&dirs.config)?.permissions().mode() & 0o077, 0);
    }
    fs::remove_dir(&dirs.data)?;
    fs::write(&dirs.data, b"file")?;
    assert!(dirs.create().is_err());
    fs::remove_dir_all(root)
}

#[test]
fn login_and_server_snapshot_round_trip() {
    use sorcery_proto::identity::Identity;
    let id = Identity::generate();
    let login = ClientPacket::Login {
        proof: id.sign_challenge(&[1; 32], &[2; 32]),
        nick: "Маг".into(),
        os: "Linux".into(),
        password: None,
    };
    assert!(decode::<ClientPacket>(&encode(&login).unwrap()).unwrap() == login);
    let event = ServerPacket::MemberUpdated(Member {
        session: 8,
        uid: id.uid(),
        nick: "Маг".into(),
        channel: 7,
        groups: vec![1, 2],
        status: Status::default(),
        talk_granted: false,
    });
    assert!(decode::<ServerPacket>(&encode(&event).unwrap()).unwrap() == event);
}
