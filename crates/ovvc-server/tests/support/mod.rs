//! Test fixtures for the server integration tests.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use ovvc_core::{GuildId, Identity, Storage};

pub fn identity(seed: u8) -> Identity {
    Identity::from_seed([seed; 32])
}

pub fn guild_root(data_dir: &Path, id: GuildId) -> PathBuf {
    data_dir.join("guilds").join(id.to_hex())
}

/// Create a guild store root. `server` is added to the roster before the
/// founder adopts it, which is what an owner does before exporting a bundle.
pub fn create_guild(
    data_dir: &Path,
    id: GuildId,
    owner: &Identity,
    server: Option<&Identity>,
) -> PathBuf {
    let root = guild_root(data_dir, id);
    std::fs::create_dir_all(&root).unwrap();
    let mut store = ovvc_store::Store::open(&root).unwrap();
    store
        .create_guild_with_id(id, "test", "owner", owner)
        .unwrap();
    if let Some(server) = server {
        store
            .append_member_joined(id, "server", server)
            .unwrap();
    }
    store.adopt_roster(id, owner).unwrap();
    root
}
