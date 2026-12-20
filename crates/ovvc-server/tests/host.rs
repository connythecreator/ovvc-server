//! Guild host behaviour: roster refusal, per-guild stores and listen ports.

mod support;

use ovvc_core::{GuildId, Storage};
use ovvc_server_core::{GuildConfig, GuildMode, Host, HostError};
use support::{create_guild, guild_root, identity};

#[tokio::test]
async fn a_guild_directory_without_a_roster_is_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let id = GuildId([7; 32]);
    let root = guild_root(dir.path(), id);
    std::fs::create_dir_all(&root).unwrap();
    let mut store = ovvc_store::Store::open(&root).unwrap();
    store
        .create_guild_with_id(id, "test", "owner", &identity(1))
        .unwrap();
    drop(store);

    let host = Host::open(dir.path().to_path_buf(), identity(2)).unwrap();
    assert!(host.guilds().is_empty(), "the guild must not be hosted");
    assert_eq!(host.warnings().len(), 1);
    assert!(
        host.warnings()[0].reason.contains("RosterAdopted"),
        "unexpected warning: {}",
        host.warnings()[0].reason
    );
}

#[tokio::test]
async fn open_finds_a_roster_established_guild() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let id = GuildId([7; 32]);
    create_guild(dir.path(), id, &owner, Some(&server));

    let host = Host::open(dir.path().to_path_buf(), server).unwrap();
    let guilds = host.guilds();
    assert_eq!(guilds.len(), 1);
    assert_eq!(guilds[0].id, id);
    assert_eq!(guilds[0].name, "test");
    assert!(guilds[0].listening.is_empty());
}

#[tokio::test]
async fn two_guilds_bind_different_ports() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    for seed in [7u8, 8u8] {
        create_guild(dir.path(), GuildId([seed; 32]), &owner, Some(&server));
    }

    let mut host = Host::open(dir.path().to_path_buf(), server).unwrap();
    let modes = [
        GuildConfig {
            id: GuildId([7; 32]).to_hex(),
            mode: GuildMode::Hosted,
            listen: vec!["/ip4/0.0.0.0/tcp/0".to_string()],
        },
        GuildConfig {
            id: GuildId([8; 32]).to_hex(),
            mode: GuildMode::Hosted,
            listen: vec!["/ip4/0.0.0.0/tcp/0".to_string()],
        },
    ];
    host.start_all(&modes).await.unwrap();
    let mut ports: Vec<std::collections::HashSet<u16>> = Vec::new();
    for guild in host.guilds() {
        let guild_ports: std::collections::HashSet<u16> = guild
            .listening
            .iter()
            .filter_map(|address| {
                address.iter().find_map(|protocol| match protocol {
                    libp2p::multiaddr::Protocol::Tcp(port) => Some(port),
                    _ => None,
                })
            })
            .collect();
        assert!(!guild_ports.is_empty(), "each guild must listen on TCP");
        ports.push(guild_ports);
    }
    assert_eq!(ports.len(), 2, "both guilds must listen");
    assert!(
        ports[0].is_disjoint(&ports[1]),
        "guilds must not share a port: {:?}",
        ports
    );
    host.shutdown().await;
}

#[tokio::test]
async fn a_guild_without_the_server_is_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let id = GuildId([13; 32]);
    create_guild(dir.path(), id, &owner, None);

    let host = Host::open(dir.path().to_path_buf(), server).unwrap();
    assert!(host.guilds().is_empty(), "the guild must not be hosted");
    assert_eq!(host.warnings().len(), 1);
    assert!(
        host.warnings()[0].reason.contains("not a member"),
        "unexpected warning: {}",
        host.warnings()[0].reason
    );
}

#[tokio::test]
async fn one_broken_guild_does_not_stop_the_others() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let good = GuildId([7; 32]);
    create_guild(dir.path(), good, &owner, Some(&server));

    let broken = guild_root(dir.path(), GuildId([9; 32]));
    std::fs::create_dir_all(&broken).unwrap();

    let host = Host::open(dir.path().to_path_buf(), server).unwrap();
    assert_eq!(host.guilds().len(), 1, "the good guild must still start");
    assert_eq!(host.guilds()[0].id, good);
    assert_eq!(host.warnings().len(), 1);
    assert!(host.warnings()[0].dir.ends_with(GuildId([9; 32]).to_hex()));
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlinked_guild_directory_is_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let id = GuildId([7; 32]);
    let source = create_guild(&dir.path().join("peer"), id, &owner, Some(&server));

    let data = dir.path().join("server");
    let guilds = data.join("guilds");
    std::fs::create_dir_all(&guilds).unwrap();
    std::os::unix::fs::symlink(&source, guilds.join(id.to_hex())).unwrap();

    let host = Host::open(data, server).unwrap();
    assert!(host.guilds().is_empty(), "a symlinked guild is not hosted");
    assert_eq!(host.warnings().len(), 1);
    assert!(
        host.warnings()[0].reason.contains("symlink"),
        "unexpected warning: {}",
        host.warnings()[0].reason
    );
}

#[allow(clippy::err_expect)]
#[tokio::test]
async fn a_bound_port_is_reported_as_no_listener() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let id = GuildId([14; 32]);
    create_guild(dir.path(), id, &owner, Some(&server));

    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = held.local_addr().unwrap().port();
    let mut host = Host::open(dir.path().to_path_buf(), server).unwrap();
    let listen = vec![format!("/ip4/127.0.0.1/tcp/{port}").parse().unwrap()];
    let error = host
        .start_guild(id, listen)
        .await
        .err()
        .expect("a taken port must not report a healthy guild");
    assert!(
        matches!(error, HostError::NoListener { .. } | HostError::Node { .. }),
        "a taken port must be reported as a failure, got: {error}"
    );
}

#[tokio::test]
async fn one_guild_failing_to_bind_does_not_stop_the_others() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let held_guild = GuildId([7; 32]);
    let free_guild = GuildId([8; 32]);
    create_guild(dir.path(), held_guild, &owner, Some(&server));
    create_guild(dir.path(), free_guild, &owner, Some(&server));

    // Hold the port the first guild is configured to use.
    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = held.local_addr().unwrap().port();

    let mut host = Host::open(dir.path().to_path_buf(), server).unwrap();
    let modes = [
        GuildConfig {
            id: held_guild.to_hex(),
            mode: GuildMode::Hosted,
            listen: vec![format!("/ip4/127.0.0.1/tcp/{port}")],
        },
        GuildConfig {
            id: free_guild.to_hex(),
            mode: GuildMode::Hosted,
            listen: vec!["/ip4/0.0.0.0/tcp/0".to_string()],
        },
    ];
    host.start_all(&modes).await.unwrap();

    let statuses = host.guilds();
    let held_status = statuses
        .iter()
        .find(|status| status.id == held_guild)
        .unwrap();
    let free_status = statuses
        .iter()
        .find(|status| status.id == free_guild)
        .unwrap();
    assert!(
        held_status.listening.is_empty(),
        "the held port must not be reported as a listener"
    );
    assert!(
        !free_status.listening.is_empty(),
        "the other guild must still start"
    );
    assert_eq!(host.warnings().len(), 1);
    assert!(host.warnings()[0].reason.contains("did not start"));
    host.shutdown().await;
}
