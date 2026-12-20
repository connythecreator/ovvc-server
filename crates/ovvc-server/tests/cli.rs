//! The optional relay server's argument surface and startup validation.

mod support;

use std::process::Command;

use ovvc_core::{GuildId, Storage, SyncCursor};

const BIN: &str = env!("CARGO_BIN_EXE_ovvc-server");

#[test]
fn guild_head_prints_the_signed_head() {
    let dir = tempfile::tempdir().unwrap();
    let owner = support::identity(1);
    let server = support::identity(2);
    let id = GuildId([7; 32]);
    let source = support::create_guild(&dir.path().join("peer"), id, &owner, Some(&server));
    let bundle = dir.path().join("bundle");
    support::sealed_bundle(&bundle, &source, id, &owner);

    let store = ovvc_store::Store::open(&source).unwrap();
    let events = store
        .events_after(id, SyncCursor::start(), 500, 8 * 1024 * 1024)
        .unwrap()
        .events;
    let head = events.last().unwrap().id().unwrap();

    let out = Command::new(BIN)
        .args(["guild", "head", "--bundle"])
        .arg(&bundle)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "guild head failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains(&id.to_hex()), "missing guild id in {text}");
    assert!(
        text.contains(&format!("head: {head}")),
        "missing head {head} in {text}"
    );
    assert!(
        text.contains(&format!("events: {}", events.len())),
        "missing event count in {text}"
    );
}

#[test]
fn help_lists_the_subcommands() {
    let out = Command::new(BIN).arg("--help").output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    for word in ["serve", "guild", "identity"] {
        assert!(text.contains(word), "missing {word} in {text}");
    }
}

#[test]
fn identity_show_prints_author_and_peer() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(BIN)
        .args(["identity", "show", "--identity"])
        .arg(dir.path().join("server.key"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "identity show failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("author:"), "missing author in {text}");
    assert!(text.contains("peer:"), "missing peer in {text}");
}

#[test]
fn guild_list_prints_a_roster_established_guild() {
    let dir = tempfile::tempdir().unwrap();
    let id = GuildId([7; 32]);
    let server = support::identity(2);
    support::create_guild(dir.path(), id, &support::identity(1), Some(&server));
    std::fs::write(dir.path().join("server.key"), server.seed()).unwrap();

    let out = Command::new(BIN)
        .args(["guild", "list", "--data-dir"])
        .arg(dir.path())
        .arg("--identity")
        .arg(dir.path().join("server.key"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "guild list failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains(&id.to_hex()), "missing guild id in {text}");
    assert!(text.contains("test"), "missing guild name in {text}");
    assert!(text.contains("listening=0"), "missing status in {text}");
}

#[test]
fn guild_import_requires_an_expected_head() {
    let dir = tempfile::tempdir().unwrap();
    let guild = GuildId([7; 32]).to_hex();
    let out = Command::new(BIN)
        .args(["guild", "import", "--guild", &guild, "--bundle"])
        .arg(dir.path().join("bundle"))
        .arg("--data-dir")
        .arg(dir.path())
        .arg("--identity")
        .arg(dir.path().join("server.key"))
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--expect-head"), "stderr: {stderr}");
}

#[test]
fn guild_create_requires_an_expected_head() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(BIN)
        .args(["guild", "create", "--bundle"])
        .arg(dir.path().join("bundle"))
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("expect-head"), "stderr: {stderr}");
}

#[test]
fn guild_import_from_a_peer_is_not_implemented() {
    let dir = tempfile::tempdir().unwrap();
    let guild = GuildId([7; 32]).to_hex();
    let out = Command::new(BIN)
        .args(["guild", "import", "--guild", &guild, "--bundle"])
        .arg(dir.path().join("bundle"))
        .arg("--from")
        .arg("/ip4/127.0.0.1/tcp/7000")
        .arg("--data-dir")
        .arg(dir.path())
        .arg("--identity")
        .arg(dir.path().join("server.key"))
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("live fetch"), "stderr: {stderr}");
    assert!(stderr.contains("not implemented yet"), "stderr: {stderr}");
}

#[test]
fn an_invalid_listen_address_fails_before_serving() {
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(BIN)
        .arg("serve")
        .arg("--identity")
        .arg(dir.path().join("server.key"))
        .arg("--data-dir")
        .arg(dir.path())
        .arg("--listen")
        .arg("not-a-multiaddr")
        .output()
        .expect("run with a bad address");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("invalid listen multiaddr"),
        "stderr: {stderr}"
    );
}
