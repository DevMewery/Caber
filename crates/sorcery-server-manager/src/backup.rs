//! A .sorcerybak is a private, unencrypted ZIP of the durable profile.
//! Group icons live in the postcard catalog inside server.db.
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, MAIN_DB, OpenFlags};
use rustls::pki_types::PrivatePkcs8KeyDer;
use sorcery_proto::{
    admin::{Command, Reply},
    codec::Packet,
    packets::{Lifetime, Scope, ServerPacket},
    permissions::Permission,
};
use sorcery_server::{ADMIN, Catalog, GUEST, LOBBY, storage};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
};
use tempfile::{NamedTempFile, TempPath};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

const MIB: u64 = 1024 * 1024;
const MAX_DATA: u64 = 64 * 1024 * MIB;
const MAX_FILES: usize = 4096;
const CORE: [(&str, u64); 5] = [
    ("server.db", 256 * MIB),
    ("config.toml", MIB),
    ("cert.der", 64 * 1024),
    ("key.der", 64 * 1024),
    ("admin.key", 32),
];

fn parent(path: &Path) -> Result<&Path> {
    ensure!(path.file_name().is_some(), "invalid destination");
    ensure!(!path.try_exists()?, "destination already exists");
    Ok(path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new(".")))
}

fn directory(path: &Path) -> Result<()> {
    ensure!(
        path.symlink_metadata()?.is_dir(),
        "expected a real directory: {}",
        path.display()
    );
    Ok(())
}

fn regular(path: &Path) -> Result<u64> {
    let meta = path
        .symlink_metadata()
        .with_context(|| format!("checking {}", path.display()))?;
    ensure!(
        meta.is_file(),
        "expected a regular file: {}",
        path.display()
    );
    Ok(meta.len())
}

fn create(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    options.mode(0o600);
    Ok(options.create_new(true).write(true).open(path)?)
}

fn read_db(path: &Path) -> Result<Connection> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;")?;
    Ok(db)
}

fn catalog(path: &Path) -> Result<Catalog> {
    let db = read_db(path)?;
    let schema: String = db.query_row(
        "SELECT sql FROM sqlite_schema WHERE type='table' AND name='catalog'
         AND (SELECT count(*) FROM sqlite_schema)=1",
        [],
        |row| row.get(0),
    )?;
    ensure!(
        schema == "CREATE TABLE catalog (id INTEGER PRIMARY KEY CHECK(id=1), data BLOB NOT NULL)",
        "unsupported catalog schema"
    );
    let check: String = db.query_row("PRAGMA integrity_check(1)", [], |row| row.get(0))?;
    ensure!(check == "ok", "damaged database");
    let bytes: Vec<u8> = db.query_row(
        "SELECT data FROM catalog WHERE id=1 AND typeof(data)='blob'
         AND length(data)<=?1 AND (SELECT count(*) FROM catalog)=1",
        [64 * MIB],
        |row| row.get(0),
    )?;
    let (c, rest) = postcard::take_from_bytes::<Catalog>(&bytes)
        .map_err(|e| anyhow::anyhow!("invalid catalog: {e}"))?;
    ensure!(
        rest.is_empty() && postcard::to_allocvec(&c).is_ok_and(|v| v == bytes),
        "noncanonical catalog"
    );
    validate(&c)?;
    Ok(c)
}

fn validate(c: &Catalog) -> Result<()> {
    ensure!(
        c.channels.len() <= 1024
            && c.groups.len() <= 256
            && c.bans.len() <= 1024
            && c.files.len() <= MAX_FILES,
        "catalog limits exceeded"
    );
    let lobby = c.channels.get(&LOBBY).context("missing lobby")?;
    ensure!(
        lobby.parent.is_none()
            && lobby.lifetime == Lifetime::Permanent
            && !lobby.locked
            && lobby.slots.is_none()
            && lobby.thresholds.needed_power(Permission::Join) == 0
            && !["[cspacer", "[lspacer", "[rspacer", "[*spacer", "[spacer"]
                .iter()
                .any(|tag| lobby.name.starts_with(tag)),
        "invalid lobby"
    );
    for (&id, ch) in &c.channels {
        ensure!(
            id == ch.id && ch.valid() && ch.locked == c.passwords.contains_key(&id),
            "invalid channel {id}"
        );
        let mut cursor = ch.parent;
        let mut depth = 0;
        while let Some(p) = cursor {
            depth += 1;
            ensure!(depth < c.channels.len(), "channel cycle");
            let ancestor = c.channels.get(&p).context("missing parent channel")?;
            ensure!(
                !matches!(
                    (&ancestor.lifetime, &ch.lifetime),
                    (
                        Lifetime::Temporary,
                        Lifetime::Permanent | Lifetime::SemiPermanent
                    ) | (Lifetime::SemiPermanent, Lifetime::Permanent)
                ),
                "invalid channel lifetime"
            );
            cursor = ancestor.parent;
        }
    }
    ensure!(
        c.passwords
            .iter()
            .all(|(id, hash)| c.channels.contains_key(id)
                && hash.starts_with("$argon2id$")
                && hash.len() <= 512),
        "invalid channel password"
    );
    for id in [GUEST, ADMIN] {
        ensure!(
            c.groups.get(&id).is_some_and(|g| g.scope == Scope::Server),
            "missing server group {id}"
        );
    }
    for (&id, g) in &c.groups {
        ensure!(
            id == g.id && ServerPacket::GroupUpdated(g.clone()).valid(),
            "invalid group {id}"
        );
        if let Scope::Channel(ch) = g.scope {
            ensure!(c.channels.contains_key(&ch), "missing group channel");
        }
    }
    ensure!(
        c.keys.values().all(|g| c.groups.contains_key(g)),
        "invalid privilege key"
    );
    for ids in c.memberships.values() {
        ensure!(
            !ids.is_empty()
                && ids.len() <= 255
                && ids.iter().all(|g| c.groups.contains_key(g))
                && ids.iter().collect::<BTreeSet<_>>().len() == ids.len(),
            "invalid membership"
        );
    }
    ensure!(
        c.bans.values().all(|b| b.reason.len() <= 512),
        "invalid ban"
    );
    let mut remaining = MAX_DATA;
    let mut counts = BTreeMap::new();
    for (&id, (channel, info)) in &c.files {
        let count = counts.entry(channel).or_insert(0);
        *count += 1;
        ensure!(
            *count <= 1024
                && id == info.id
                && c.channels.contains_key(channel)
                && ServerPacket::FileEntry(*channel, info.clone()).valid(),
            "invalid file {id}"
        );
        remaining = remaining
            .checked_sub(info.size)
            .context("backup exceeds 64 GiB of files")?;
    }
    Ok(())
}

fn inspect(root: &Path, db: &Path) -> Result<Catalog> {
    directory(&root.join("files"))?;
    for (name, limit) in CORE {
        let size = if name == "server.db" {
            regular(db)?
        } else {
            regular(&root.join(name))?
        };
        ensure!(
            (1..=limit).contains(&size) && (name != "admin.key" || size == 32),
            "invalid size for {name}"
        );
    }
    storage::load_config(root).map_err(|_| anyhow::anyhow!("invalid config.toml"))?;
    let cert = fs::read(root.join("cert.der"))?;
    let key = PrivatePkcs8KeyDer::from(fs::read(root.join("key.der"))?);
    let signing_key = rustls::crypto::ring::sign::any_supported_type(&key.into())?;
    rustls::sign::CertifiedKey::new(vec![cert.into()], signing_key)
        .keys_match()
        .context("invalid TLS certificate or key")?;
    catalog(db)
}

// Bound actual bytes, including when a ZIP header or an input file lies about its size.
fn transfer(
    mut input: impl Read,
    mut output: impl Write,
    size: u64,
    hash: Option<[u8; 32]>,
) -> Result<()> {
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0; 65536];
    let mut left = size;
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        left = left.checked_sub(n as u64).context("file too long")?;
        if hash.is_some() {
            hasher.update(&buf[..n]);
        }
        output.write_all(&buf[..n])?;
    }
    ensure!(left == 0, "truncated file");
    if let Some(expected) = hash {
        ensure!(*hasher.finalize().as_bytes() == expected, "BLAKE3 mismatch");
    }
    Ok(())
}

fn pack(root: &Path, db: &Path, output: &mut File) -> Result<()> {
    let c = inspect(root, db)?;
    let mut zip = ZipWriter::new(output);
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .unix_permissions(0o600);
    for (name, limit) in CORE {
        let path = if name == "server.db" {
            db.to_owned()
        } else {
            root.join(name)
        };
        let size = regular(&path)?;
        ensure!(size <= limit, "oversized {name}");
        zip.start_file(name, options)?;
        transfer(File::open(path)?, &mut zip, size, None)?;
    }
    for (id, (_, info)) in c.files {
        let name = format!("files/{id}");
        let path = root.join(&name);
        ensure!(regular(&path)? == info.size, "wrong size for {name}");
        zip.start_file(&name, options.large_file(info.size >= u32::MAX as u64))?;
        transfer(File::open(path)?, &mut zip, info.size, Some(info.blake3))
            .with_context(|| format!("checking {name}"))?;
    }
    zip.finish()?.sync_all()?;
    Ok(())
}

pub fn export(root: &Path, archive: &Path) -> Result<()> {
    directory(root)?;
    let mut output = NamedTempFile::new_in(parent(archive)?)?;
    let lock_path = root.join("profile.lock");
    if lock_path.try_exists()? {
        regular(&lock_path)?;
    }
    let guard = crate::control::offline(root)?;
    if guard.is_none() {
        regular(&root.join("admin.addr"))?;
        regular(&root.join("admin.key"))?;
        let snapshots = root.join("snapshots");
        if snapshots.exists() {
            directory(&snapshots)?;
        }
        let Reply::BackupReady { snapshot_id } = crate::request(root, Command::PrepareBackup)?
        else {
            bail!("server did not prepare a backup");
        };
        directory(&snapshots)?;
        let snapshot = snapshots.join(snapshot_id.to_string());
        directory(&snapshot)?;
        let result = pack(&snapshot, &snapshot.join("server.db"), output.as_file_mut());
        fs::remove_dir_all(&snapshot).context("could not remove private server snapshot")?;
        result?;
    } else {
        // Store::open performs destructive startup housekeeping.
        let source = root.join("server.db");
        ensure!(regular(&source)? <= CORE[0].1, "oversized database");
        let snapshot = NamedTempFile::new_in(root)?;
        read_db(&source)?.backup(MAIN_DB, snapshot.path(), None)?;
        pack(root, snapshot.path(), output.as_file_mut())?;
        snapshot.close()?;
    }
    output.persist_noclobber(archive)?;
    Ok(())
}

// Bound the central directory before zip allocates its index. The writer emits
// single-disk archives without comments and, for large offsets, a ZIP64 footer.
fn open_archive(mut input: File) -> Result<ZipArchive<File>> {
    let length = input.metadata()?.len();
    ensure!(length <= MAX_DATA + 260 * MIB, "archive too large");
    let mut end = [0u8; 22];
    input.seek(SeekFrom::End(-22))?;
    input.read_exact(&mut end)?;
    ensure!(
        &end[..8] == b"PK\x05\x06\0\0\0\0" && end[20..] == [0, 0] && end[8..10] == end[10..12],
        "invalid ZIP footer"
    );
    let count = u16::from_le_bytes([end[10], end[11]]) as usize;
    let size = u32::from_le_bytes(end[12..16].try_into()?) as u64;
    let offset = u32::from_le_bytes(end[16..20].try_into()?);
    ensure!(
        (CORE.len()..=CORE.len() + MAX_FILES).contains(&count) && size <= MIB,
        "invalid archive directory size"
    );
    if offset == u32::MAX && length != offset as u64 + size + 22 {
        let mut footer = [0u8; 76];
        input.seek(SeekFrom::End(-98))?;
        input.read_exact(&mut footer)?;
        ensure!(
            &footer[..4] == b"PK\x06\x06"
                && &footer[56..60] == b"PK\x06\x07"
                && footer[64..72] == (length - 98).to_le_bytes()
                && footer[24..32] == (count as u64).to_le_bytes()
                && footer[32..40] == (count as u64).to_le_bytes()
                && footer[40..48] == size.to_le_bytes()
                && length >= size + 98
                && footer[48..56] == (length - size - 98).to_le_bytes(),
            "invalid ZIP64 footer"
        );
    } else {
        ensure!(offset as u64 + size + 22 == length, "invalid ZIP offset");
    }
    let mut zip = ZipArchive::new(input.try_clone()?)?;
    ensure!(
        zip.offset() == 0 && zip.len() == count,
        "duplicate entries or invalid archive"
    );
    // The central directory must describe exactly the local records, without
    // aliases, overlaps or a second set of paths hidden in the local headers.
    let mut next = 0;
    for i in 0..count {
        let entry = zip.by_index_raw(i)?;
        ensure!(entry.header_start() == next, "non-contiguous ZIP records");
        input.seek(SeekFrom::Start(next + 26))?;
        let mut lengths = [0; 4];
        input.read_exact(&mut lengths)?;
        let n = u16::from_le_bytes([lengths[0], lengths[1]]) as usize;
        let mut name = [0; 26]; // "files/" plus a decimal u64
        ensure!(n <= name.len(), "oversized entry name");
        input.read_exact(&mut name[..n])?;
        ensure!(&name[..n] == entry.name_raw(), "inconsistent entry names");
        next = entry
            .data_start()
            .checked_add(entry.compressed_size())
            .context("invalid entry extent")?;
        ensure!(next <= length, "entry outside archive");
    }
    ensure!(next == zip.central_directory_start(), "invalid ZIP layout");
    Ok(zip)
}

fn extract(
    zip: &mut ZipArchive<File>,
    root: &Path,
    name: &str,
    limit: u64,
    hash: Option<[u8; 32]>,
) -> Result<()> {
    // Only names generated from constants or numeric catalog IDs reach join().
    let mut entry = zip
        .by_name(name)
        .with_context(|| format!("missing {name}"))?;
    let size = entry.size();
    ensure!(
        entry.name_raw() == name.as_bytes()
            && entry.is_file()
            && entry
                .unix_mode()
                .is_none_or(|m| matches!(m & 0o170000, 0 | 0o100000))
            && !entry.encrypted()
            && entry.compression() == CompressionMethod::Stored
            && entry.compressed_size() == size
            && size <= limit
            && (hash.is_none() || size == limit),
        "invalid archive entry {name}"
    );
    let mut file = create(&root.join(name))?;
    transfer(&mut entry, &mut file, size, hash).with_context(|| format!("reading {name}"))?;
    file.sync_all()?;
    Ok(())
}

pub fn import(archive: &Path, dest: &Path) -> Result<()> {
    let parent = parent(dest)?;
    regular(archive)?;
    let mut zip = open_archive(File::open(archive)?)?;
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    builder.permissions(fs::Permissions::from_mode(0o700));
    let stage = builder.prefix(".sorcery-").tempdir_in(parent)?;
    let root = stage.path();
    let dirs = &mut fs::DirBuilder::new();
    #[cfg(unix)]
    dirs.mode(0o700);
    dirs.create(root.join("files"))?;
    for (name, limit) in CORE {
        extract(&mut zip, root, name, limit, None)?;
    }
    let c = inspect(root, &root.join("server.db"))?;
    ensure!(
        zip.len() == CORE.len() + c.files.len(),
        "unexpected archive entries"
    );
    for (id, (_, info)) in c.files {
        extract(
            &mut zip,
            root,
            &format!("files/{id}"),
            info.size,
            Some(info.blake3),
        )?;
    }
    create(&root.join("profile.lock"))?;
    // Keep TempDir responsible for recursive cleanup until the no-replace
    // rename succeeds. A filesystem unable to publish exclusively must fail.
    TempPath::try_from_path(root)?.persist_noclobber(dest)?;
    let _ = stage.keep();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sorcery_proto::packets::FileInfo;
    use storage::{Config, Preset, Store};

    fn profile(root: &Path) -> Result<()> {
        storage::init(root, Config::default(), Preset::Friends, None)?;
        let (mut store, mut c) = Store::open(root)?;
        c.channels.get_mut(&2).unwrap().lifetime = Lifetime::Temporary;
        c.groups.get_mut(&GUEST).unwrap().icon = Some(vec![42; 1024]);
        let info = FileInfo {
            id: 7,
            name: "voice.txt".into(),
            size: 5,
            blake3: *blake3::hash(b"voice").as_bytes(),
        };
        c.files.insert(7, (2, info));
        fs::write(root.join("files/7"), b"voice")?;
        fs::write(root.join("files/8.part"), b"partial")?;
        store.save(&c)
    }

    #[test]
    fn offline_round_trip_preserves_temporary_data_icons_and_secrets() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("source");
        let dest = tmp.path().join("restored");
        let archive = tmp.path().join("copy.sorcerybak");
        profile(&root)?;
        let before = fs::read(root.join("server.db"))?;
        export(&root, &archive)?;
        assert_eq!(before, fs::read(root.join("server.db"))?);
        assert!(root.join("files/8.part").exists());
        assert!(export(&root, &archive).is_err());
        import(&archive, &dest)?;
        assert!(import(&archive, &dest).is_err());
        for (name, _) in &CORE[1..] {
            assert_eq!(fs::read(root.join(name))?, fs::read(dest.join(name))?);
        }
        let c = catalog(&dest.join("server.db"))?;
        assert_eq!(c.channels[&2].lifetime, Lifetime::Temporary);
        assert_eq!(c.groups[&GUEST].icon, Some(vec![42; 1024]));
        assert_eq!(fs::read(dest.join("files/7"))?, b"voice");
        assert!(!dest.join("files/8.part").exists());
        #[cfg(unix)]
        for path in [
            archive,
            dest.clone(),
            dest.join("files"),
            dest.join("files/7"),
            dest.join("key.der"),
        ] {
            let meta = path.metadata()?;
            assert_eq!(
                meta.permissions().mode() & 0o777,
                if meta.is_dir() { 0o700 } else { 0o600 }
            );
        }
        Ok(())
    }

    #[test]
    fn locked_or_corrupt_profile_leaves_no_archive() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("source");
        let archive = tmp.path().join("copy.sorcerybak");
        profile(&root)?;
        let lock = OpenOptions::new()
            .write(true)
            .open(root.join("profile.lock"))?;
        fs2::FileExt::try_lock_exclusive(&lock)?;
        assert!(export(&root, &archive).is_err());
        drop(lock);
        fs::write(root.join("files/7"), b"wrong")?;
        assert!(export(&root, &archive).is_err());
        assert_eq!(fs::read_dir(tmp.path())?.count(), 1);
        Ok(())
    }

    #[test]
    fn import_rejects_bad_hash_paths_and_tls_without_publishing() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("source");
        let other = tmp.path().join("other");
        let dest = tmp.path().join("dest");
        let archive = tmp.path().join("bad.sorcerybak");
        profile(&root)?;
        profile(&other)?;
        for name in [
            "files/7",
            "../escape",
            "files/../escape",
            "files\\7",
            "files/07",
            "bad-tls",
        ] {
            let mut zip = ZipWriter::new(File::create(&archive)?);
            let options =
                SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            for (file, _) in CORE {
                zip.start_file(file, options)?;
                let source = if file == "key.der" && name == "bad-tls" {
                    &other
                } else {
                    &root
                };
                zip.write_all(&fs::read(source.join(file))?)?;
            }
            zip.start_file(if name == "bad-tls" { "files/7" } else { name }, options)?;
            zip.write_all(if name == "files/7" {
                b"wrong"
            } else {
                b"voice"
            })?;
            zip.finish()?;
            assert!(import(&archive, &dest).is_err(), "{name}");
            assert!(!dest.exists());
            assert_eq!(fs::read_dir(tmp.path())?.count(), 3);
        }
        Ok(())
    }

    #[test]
    fn rejects_dangling_references_cycles_and_malformed_icons() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        profile(tmp.path())?;
        let c = catalog(&tmp.path().join("server.db"))?;
        let mut bad = c.clone();
        bad.files.get_mut(&7).unwrap().0 = 999;
        assert!(validate(&bad).is_err());
        let mut bad = c.clone();
        bad.channels.get_mut(&3).unwrap().parent = Some(4);
        bad.channels.get_mut(&4).unwrap().parent = Some(3);
        assert!(validate(&bad).is_err());
        let mut bad = c;
        bad.groups.get_mut(&GUEST).unwrap().icon = Some(vec![0; 1023]);
        assert!(validate(&bad).is_err());
        Ok(())
    }
}
