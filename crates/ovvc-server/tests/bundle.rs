//! Owner-produced bundle import: roster, membership, parity and atomicity.

mod support;

use std::path::{Path, PathBuf};

use ovvc_core::{EventId, GuildId, Identity, SignedEvent, Storage, SyncCursor};
use ovvc_server_core::bundle::{MAX_BUNDLE_BYTES, MAX_MANIFEST_BYTES, MAX_SHARD_BYTES};
use ovvc_server_core::{
    ImportError, ensure_event_guild, import_bundle, import_bundle_with, seal_bundle,
};
use support::{create_guild, guild_root, identity};

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn make_bundle(
    root: &Path,
    source: &Path,
    id: GuildId,
    founder: &Identity,
    parity: bool,
) -> PathBuf {
    let bundle = root.join("bundle");
    std::fs::create_dir_all(&bundle).unwrap();
    copy_dir(source, &bundle.join("store"));
    let manifest = format!(
        "format = 1\nguild = \"{}\"\nfounder = \"{}\"\n",
        id.to_hex(),
        founder.author_id()
    );
    std::fs::write(bundle.join("manifest.toml"), manifest).unwrap();
    // Seal the head exactly as the owner's `guild seal` would.
    seal_bundle(&bundle, founder).unwrap();
    if parity {
        let content = log_content(source, id);
        write_parity(&bundle, id, &content);
    }
    bundle
}

fn all_events(root: &Path, guild: GuildId) -> Vec<SignedEvent> {
    let store = ovvc_store::Store::open(root).unwrap();
    let mut cursor = SyncCursor::start();
    let mut out = Vec::new();
    loop {
        let page = store
            .events_after(guild, cursor, 500, 8 * 1024 * 1024)
            .unwrap();
        if page.events.is_empty() {
            break;
        }
        cursor = SyncCursor::after(page.events.last().unwrap()).unwrap();
        let more = page.more;
        out.extend(page.events);
        if !more {
            break;
        }
    }
    out
}

fn prefix_store(root: &Path, events: &[SignedEvent]) -> PathBuf {
    let dir = root.join("store");
    std::fs::create_dir_all(&dir).unwrap();
    let mut store = ovvc_store::Store::open(&dir).unwrap();
    for event in events {
        store.import_event(event.clone()).unwrap();
    }
    dir
}

/// The parity content the server binds to: every event id in log order.
fn log_content(source: &Path, guild: GuildId) -> Vec<u8> {
    let store = ovvc_store::Store::open(source).unwrap();
    let mut cursor = SyncCursor::start();
    let mut content = Vec::new();
    loop {
        let page = store
            .events_after(guild, cursor, 500, 8 * 1024 * 1024)
            .unwrap();
        if page.events.is_empty() {
            break;
        }
        for event in &page.events {
            content.extend_from_slice(event.id().unwrap().as_bytes());
        }
        cursor = SyncCursor::after(page.events.last().unwrap()).unwrap();
        if !page.more {
            break;
        }
    }
    content
}

fn write_parity(bundle: &Path, id: GuildId, content: &[u8]) {
    let (manifest, shards) = ovvc_erasure::encode(content, 2, 3, *id.as_bytes(), 0).unwrap();
    let dir = bundle.join("parity").join("0");
    std::fs::create_dir_all(&dir).unwrap();

    let mut text = format!(
        "guild = \"{}\"\nbatch = 0\nk = 2\nn = 3\ntotal_bytes = {}\n",
        id.to_hex(),
        content.len()
    );
    text.push_str(&format!(
        "content_blake3 = \"{}\"\n",
        blake3::hash(content).to_hex()
    ));
    text.push_str(&format!(
        "merkle_root = \"{}\"\n",
        hex::encode(manifest.merkle_root)
    ));
    text.push_str("shard_blake3 = [");
    for (index, hash) in manifest.shard_hashes.iter().enumerate() {
        if index > 0 {
            text.push_str(", ");
        }
        text.push_str(&format!("\"{}\"", hex::encode(hash)));
    }
    text.push_str("]\n");
    std::fs::write(dir.join("manifest.toml"), text).unwrap();

    for shard in &shards {
        std::fs::write(dir.join(format!("shard-{}.bin", shard.index)), &shard.bytes).unwrap();
    }
}

fn no_partial_guild(dest: &Path, id: GuildId) {
    assert!(
        !guild_root(dest, id).exists(),
        "a refused import must not create the guild directory"
    );
    if let Ok(entries) = std::fs::read_dir(dest.join("guilds")) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            assert!(
                !name.to_string_lossy().starts_with(".tmp-"),
                "a refused import left a temp directory: {name:?}"
            );
        }
    }
}

/// Replace a file with a sparse one of the given length, cheaply.
fn sparse(path: &Path, len: u64) {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .unwrap();
    file.set_len(len).unwrap();
}

#[test]
fn a_wrong_guild_flag_is_refused_before_staging() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let id = GuildId([7; 32]);
    let source = create_guild(dir.path().join("peer").as_path(), id, &owner, Some(&server));
    let bundle = make_bundle(dir.path(), &source, id, &owner, false);
    let dest = dir.path().join("server");

    let error = import_bundle_with(
        &bundle,
        &dest,
        server.author_id(),
        Some(GuildId([9; 32])),
        None,
    )
    .unwrap_err();
    assert!(matches!(error, ImportError::GuildFlag { .. }), "{error}");
    no_partial_guild(&dest, id);
    assert!(
        !dest.join("guilds").exists(),
        "the flag is checked before the guilds directory is created"
    );
}

#[test]
fn an_expected_head_that_does_not_match_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let id = GuildId([7; 32]);
    let source = create_guild(dir.path().join("peer").as_path(), id, &owner, Some(&server));
    let bundle = make_bundle(dir.path(), &source, id, &owner, false);
    let dest = dir.path().join("server");

    let error = import_bundle_with(
        &bundle,
        &dest,
        server.author_id(),
        None,
        Some(EventId([0; 32])),
    )
    .unwrap_err();
    assert!(matches!(error, ImportError::HeadMismatch { .. }), "{error}");
    no_partial_guild(&dest, id);
}

#[test]
fn an_oversized_manifest_is_refused_before_reading() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let id = GuildId([7; 32]);
    let source = create_guild(dir.path().join("peer").as_path(), id, &owner, Some(&server));
    let bundle = make_bundle(dir.path(), &source, id, &owner, false);
    let dest = dir.path().join("server");
    sparse(&bundle.join("manifest.toml"), MAX_MANIFEST_BYTES + 1);

    let error = import_bundle(&bundle, &dest, server.author_id()).unwrap_err();
    assert!(matches!(error, ImportError::TooLarge { .. }), "{error}");
    no_partial_guild(&dest, id);
}

#[test]
#[cfg(unix)]
fn a_symlinked_manifest_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let id = GuildId([7; 32]);
    let source = create_guild(dir.path().join("peer").as_path(), id, &owner, Some(&server));
    let bundle = make_bundle(dir.path(), &source, id, &owner, false);
    let dest = dir.path().join("server");

    let manifest = bundle.join("manifest.toml");
    let real = bundle.join("manifest.real");
    std::fs::rename(&manifest, &real).unwrap();
    std::os::unix::fs::symlink(&real, &manifest).unwrap();

    let error = import_bundle(&bundle, &dest, server.author_id()).unwrap_err();
    assert!(matches!(error, ImportError::NotRegular { .. }), "{error}");
    no_partial_guild(&dest, id);
}

#[test]
#[cfg(unix)]
fn a_fifo_manifest_is_refused_without_blocking() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let id = GuildId([7; 32]);
    let source = create_guild(dir.path().join("peer").as_path(), id, &owner, Some(&server));
    let bundle = make_bundle(dir.path(), &source, id, &owner, false);
    let dest = dir.path().join("server");

    let manifest = bundle.join("manifest.toml");
    std::fs::remove_file(&manifest).unwrap();
    let status = std::process::Command::new("mkfifo")
        .arg(&manifest)
        .status()
        .expect("mkfifo");
    assert!(status.success(), "mkfifo failed");

    // The type check happens on metadata, so a blocking read is never reached.
    let error = import_bundle(&bundle, &dest, server.author_id()).unwrap_err();
    assert!(matches!(error, ImportError::NotRegular { .. }), "{error}");
    no_partial_guild(&dest, id);
}

#[test]
fn an_oversized_bundle_is_refused_before_opening_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let id = GuildId([7; 32]);
    let source = create_guild(dir.path().join("peer").as_path(), id, &owner, Some(&server));
    let bundle = make_bundle(dir.path(), &source, id, &owner, false);
    let dest = dir.path().join("server");
    sparse(
        &bundle.join("store").join("padding.bin"),
        MAX_BUNDLE_BYTES + 1,
    );

    let error = import_bundle(&bundle, &dest, server.author_id()).unwrap_err();
    assert!(matches!(error, ImportError::TooLarge { .. }), "{error}");
    no_partial_guild(&dest, id);
}

#[test]
fn an_oversized_parity_shard_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let id = GuildId([7; 32]);
    let source = create_guild(dir.path().join("peer").as_path(), id, &owner, Some(&server));
    let bundle = make_bundle(dir.path(), &source, id, &owner, true);
    let dest = dir.path().join("server");
    sparse(
        &bundle.join("parity").join("0").join("shard-0.bin"),
        MAX_SHARD_BYTES + 1,
    );

    let error = import_bundle(&bundle, &dest, server.author_id()).unwrap_err();
    assert!(matches!(error, ImportError::TooLarge { .. }), "{error}");
    no_partial_guild(&dest, id);
}

#[test]
#[cfg(unix)]
fn a_symlinked_parity_shard_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let id = GuildId([7; 32]);
    let source = create_guild(dir.path().join("peer").as_path(), id, &owner, Some(&server));
    let bundle = make_bundle(dir.path(), &source, id, &owner, true);
    let dest = dir.path().join("server");

    let shard = bundle.join("parity").join("0").join("shard-0.bin");
    let real = bundle.join("parity").join("0").join("shard-0.real");
    std::fs::rename(&shard, &real).unwrap();
    std::os::unix::fs::symlink(&real, &shard).unwrap();

    let error = import_bundle(&bundle, &dest, server.author_id()).unwrap_err();
    assert!(matches!(error, ImportError::UnsafeBundle { .. }), "{error}");
    no_partial_guild(&dest, id);
}

#[test]
fn a_valid_bundle_imports() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let id = GuildId([7; 32]);
    let source = create_guild(dir.path().join("peer").as_path(), id, &owner, Some(&server));
    let bundle = make_bundle(dir.path(), &source, id, &owner, false);
    let dest = dir.path().join("server");

    let report = import_bundle(&bundle, &dest, server.author_id()).unwrap();
    assert_eq!(report.guild, id);
    assert!(report.events > 0);
    assert!(!report.parity_checked);
    assert!(guild_root(&dest, id).exists());
}

#[test]
fn a_valid_parity_batch_is_checked() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let id = GuildId([13; 32]);
    let source = create_guild(dir.path().join("peer").as_path(), id, &owner, Some(&server));
    let bundle = make_bundle(dir.path(), &source, id, &owner, true);
    let dest = dir.path().join("server");

    let report = import_bundle(&bundle, &dest, server.author_id()).unwrap();
    assert!(report.parity_checked);
    assert!(guild_root(&dest, id).exists());
}

#[test]
fn a_bundle_without_the_server_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let id = GuildId([8; 32]);
    let source = create_guild(dir.path().join("peer").as_path(), id, &owner, None);
    let bundle = make_bundle(dir.path(), &source, id, &owner, false);
    let dest = dir.path().join("server");

    let error = import_bundle(&bundle, &dest, server.author_id())
        .err()
        .unwrap();
    assert!(matches!(error, ImportError::ServerNotMember { .. }));
    assert!(
        error.to_string().contains(&server.author_id().to_string()),
        "the refusal must name the server author: {error}"
    );
    no_partial_guild(&dest, id);
}

#[test]
fn bad_parity_is_refused_and_leaves_no_directory() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let id = GuildId([9; 32]);
    let source = create_guild(dir.path().join("peer").as_path(), id, &owner, Some(&server));
    let bundle = make_bundle(dir.path(), &source, id, &owner, true);
    let dest = dir.path().join("server");

    // k = 2, n = 3: corrupt two shards so only one valid shard remains.
    for shard in ["shard-0.bin", "shard-1.bin"] {
        let path = bundle.join("parity").join("0").join(shard);
        let mut bytes = std::fs::read(&path).unwrap();
        let last = bytes.last_mut().unwrap();
        *last ^= 0xff;
        std::fs::write(&path, bytes).unwrap();
    }

    let error = import_bundle(&bundle, &dest, server.author_id())
        .err()
        .unwrap();
    assert!(matches!(error, ImportError::Parity { .. }), "got {error}");
    no_partial_guild(&dest, id);
}

#[test]
fn parity_over_unrelated_bytes_is_refused_and_leaves_no_directory() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let id = GuildId([14; 32]);
    let source = create_guild(dir.path().join("peer").as_path(), id, &owner, Some(&server));
    let bundle = make_bundle(dir.path(), &source, id, &owner, false);
    // Internally consistent parity over bytes that are not the event log.
    write_parity(&bundle, id, &vec![42u8; 256]);
    let dest = dir.path().join("server");

    let error = import_bundle(&bundle, &dest, server.author_id())
        .err()
        .unwrap();
    assert!(matches!(error, ImportError::Parity { .. }), "got {error}");
    no_partial_guild(&dest, id);
}

#[test]
fn an_event_from_another_guild_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let guild_a = GuildId([15; 32]);
    let guild_b = GuildId([16; 32]);
    let root = dir.path().join("peer");
    std::fs::create_dir_all(&root).unwrap();
    let mut store = ovvc_store::Store::open(&root).unwrap();
    store
        .create_guild_with_id(guild_a, "a", "owner", &owner)
        .unwrap();
    store
        .create_guild_with_id(guild_b, "b", "owner", &owner)
        .unwrap();
    let page = store
        .events_after(guild_b, SyncCursor::start(), 10, 1 << 20)
        .unwrap();
    let event = page.events.first().expect("guild b has events").clone();

    assert!(ensure_event_guild(&event, guild_b).is_ok());
    assert!(matches!(
        ensure_event_guild(&event, guild_a).unwrap_err(),
        ImportError::EventGuild { .. }
    ));
}

#[test]
fn a_bundle_without_a_roster_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let id = GuildId([10; 32]);

    let root = guild_root(&dir.path().join("peer"), id);
    std::fs::create_dir_all(&root).unwrap();
    let mut store = ovvc_store::Store::open(&root).unwrap();
    store
        .create_guild_with_id(id, "test", "owner", &owner)
        .unwrap();
    store.append_member_joined(id, "server", &server).unwrap();
    drop(store);

    let bundle = make_bundle(dir.path(), &root, id, &owner, false);
    let dest = dir.path().join("server");
    let error = import_bundle(&bundle, &dest, server.author_id())
        .err()
        .unwrap();
    assert!(matches!(error, ImportError::RosterMissing));
    no_partial_guild(&dest, id);
}

#[test]
fn founder_mismatch_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let id = GuildId([11; 32]);
    let source = create_guild(dir.path().join("peer").as_path(), id, &owner, Some(&server));
    let bundle = make_bundle(dir.path(), &source, id, &owner, false);
    // Keep the v2 head and signature, replace only the claimed founder.
    let path = bundle.join("manifest.toml");
    let text = std::fs::read_to_string(&path).unwrap();
    let tampered = text
        .lines()
        .map(|line| {
            if line.starts_with("founder = ") {
                format!("founder = \"{}\"", identity(9).author_id())
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&path, tampered).unwrap();

    let dest = dir.path().join("server");
    let error = import_bundle(&bundle, &dest, server.author_id())
        .err()
        .unwrap();
    assert!(matches!(error, ImportError::FounderMismatch { .. }));
    no_partial_guild(&dest, id);
}

#[test]
fn an_existing_destination_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let id = GuildId([12; 32]);
    let source = create_guild(dir.path().join("peer").as_path(), id, &owner, Some(&server));
    let bundle = make_bundle(dir.path(), &source, id, &owner, false);
    let dest = dir.path().join("server");
    std::fs::create_dir_all(guild_root(&dest, id)).unwrap();

    let error = import_bundle(&bundle, &dest, server.author_id())
        .err()
        .unwrap();
    assert!(matches!(error, ImportError::DestinationExists { .. }));
}

#[cfg(unix)]
#[test]
fn a_symlinked_store_root_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let id = GuildId([17; 32]);
    let source = create_guild(dir.path().join("peer").as_path(), id, &owner, Some(&server));
    let bundle = make_bundle(dir.path(), &source, id, &owner, false);

    let outside = dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::remove_dir_all(bundle.join("store")).unwrap();
    std::os::unix::fs::symlink(&outside, bundle.join("store")).unwrap();

    let dest = dir.path().join("server");
    let error = import_bundle(&bundle, &dest, server.author_id())
        .err()
        .unwrap();
    assert!(
        matches!(error, ImportError::UnsafeBundle { .. }),
        "got {error}"
    );
    assert!(
        std::fs::read_dir(&outside).unwrap().next().is_none(),
        "the symlink target was written"
    );
    no_partial_guild(&dest, id);
}

#[test]
fn an_unsigned_bundle_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let id = GuildId([18; 32]);
    let source = create_guild(dir.path().join("peer").as_path(), id, &owner, Some(&server));
    let bundle = make_bundle(dir.path(), &source, id, &owner, false);
    std::fs::write(
        bundle.join("manifest.toml"),
        format!(
            "format = 1\nguild = \"{}\"\nfounder = \"{}\"\n",
            id.to_hex(),
            owner.author_id()
        ),
    )
    .unwrap();

    let dest = dir.path().join("server");
    let error = import_bundle(&bundle, &dest, server.author_id())
        .err()
        .unwrap();
    assert!(matches!(error, ImportError::UnsignedBundle), "got {error}");
    no_partial_guild(&dest, id);
}

#[test]
fn a_tampered_head_signature_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let id = GuildId([19; 32]);
    let source = create_guild(dir.path().join("peer").as_path(), id, &owner, Some(&server));
    let bundle = make_bundle(dir.path(), &source, id, &owner, false);

    let path = bundle.join("manifest.toml");
    let text = std::fs::read_to_string(&path).unwrap();
    let mut value: toml::Value = toml::from_str(&text).unwrap();
    let signature = value
        .get("signature")
        .and_then(|value| value.as_str())
        .expect("sealed signature")
        .to_string();
    let mut bytes = hex::decode(signature).unwrap();
    bytes[0] ^= 0xff;
    value.as_table_mut().unwrap().insert(
        "signature".to_string(),
        toml::Value::String(hex::encode(bytes)),
    );
    std::fs::write(&path, toml::to_string(&value).unwrap()).unwrap();

    let dest = dir.path().join("server");
    let error = import_bundle(&bundle, &dest, server.author_id())
        .err()
        .unwrap();
    assert!(matches!(error, ImportError::HeadSignature), "got {error}");
    no_partial_guild(&dest, id);
}

#[test]
fn a_truncated_bundle_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let id = GuildId([20; 32]);
    let source = create_guild(dir.path().join("peer").as_path(), id, &owner, Some(&server));
    let bundle = make_bundle(dir.path(), &source, id, &owner, false);

    let events = all_events(&source, id);
    let prefix = prefix_store(&dir.path().join("prefix"), &events[..events.len() - 1]);
    std::fs::remove_dir_all(bundle.join("store")).unwrap();
    copy_dir(&prefix, &bundle.join("store"));

    let dest = dir.path().join("server");
    let error = import_bundle(&bundle, &dest, server.author_id())
        .err()
        .unwrap();
    assert!(
        matches!(error, ImportError::HeadMismatch { .. }),
        "got {error}"
    );
    no_partial_guild(&dest, id);
}

#[test]
fn a_rollback_below_the_recorded_head_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let id = GuildId([21; 32]);
    let source = create_guild(dir.path().join("peer").as_path(), id, &owner, Some(&server));
    let bundle = make_bundle(dir.path(), &source, id, &owner, false);
    let dest = dir.path().join("server");
    import_bundle(&bundle, &dest, server.author_id()).unwrap();
    std::fs::remove_dir_all(guild_root(&dest, id)).unwrap();

    let events = all_events(&source, id);
    let prefix = prefix_store(&dir.path().join("older"), &events[..events.len() - 1]);
    let old_bundle = make_bundle(&dir.path().join("older-bundle"), &prefix, id, &owner, false);
    let error = import_bundle(&old_bundle, &dest, server.author_id())
        .err()
        .unwrap();
    assert!(matches!(error, ImportError::Rollback), "got {error}");
}

#[test]
#[cfg(unix)]
fn a_symlinked_parity_directory_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let id = GuildId([7; 32]);
    let source = create_guild(dir.path().join("peer").as_path(), id, &owner, Some(&server));
    let bundle = make_bundle(dir.path(), &source, id, &owner, true);
    let dest = dir.path().join("server");

    let parity = bundle.join("parity");
    let real = bundle.join("parity-real");
    std::fs::rename(&parity, &real).unwrap();
    std::os::unix::fs::symlink(&real, &parity).unwrap();

    let error = import_bundle(&bundle, &dest, server.author_id()).unwrap_err();
    assert!(
        matches!(error, ImportError::UnsafeBundle { .. }),
        "got {error}"
    );
    no_partial_guild(&dest, id);
}
