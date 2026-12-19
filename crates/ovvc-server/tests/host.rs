//! Guild host behaviour: roster refusal, per-guild stores and listen ports.

mod support;

use ovvc_core::{GuildId, Storage};
use ovvc_server_core::{GuildConfig, GuildMode, Host, HostError};
use support::{create_guild, guild_root, identity};

#[tokio::test]
async fn open_refuses_a_guild_directory_without_a_roster() {
    let dir = tempfile::tempdir().unwrap();
    let id = GuildId([7; 32]);
    let root = guild_root(dir.path(), id);
    std::fs::create_dir_all(&root).unwrap();
    let mut store = ovvc_store::Store::open(&root).unwrap();
    store
        .create_guild_with_id(id, "test", "owner", &identity(1))
        .unwrap();
    drop(store);

    let error = Host::open(dir.path().to_path_buf(), identity(2))
        .err()
        .expect("a guild without a roster must be refused");
    assert!(matches!(error, HostError::RosterMissing { .. }));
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

#[allow(clippy::err_expect)]
#[tokio::test]
async fn open_refuses_a_guild_without_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let owner = identity(1);
    let server = identity(2);
    let id = GuildId([13; 32]);
    create_guild(dir.path(), id, &owner, None);

    let error = Host::open(dir.path().to_path_buf(), server)
        .err()
        .expect("a guild without the server must be refused");
    assert!(matches!(error, HostError::ServerNotMember { .. }));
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
