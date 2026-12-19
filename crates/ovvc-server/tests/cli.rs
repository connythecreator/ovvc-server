//! The optional relay server's argument surface and startup validation.

use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_ovvc-server");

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
