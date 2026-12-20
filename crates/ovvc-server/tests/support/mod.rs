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

/// Create a signed bundle from a guild store root.
///
/// The manifest starts at format 1 and `seal_bundle` upgrades it, exactly as
/// the owner's `guild seal` does.
pub fn sealed_bundle(bundle: &Path, source: &Path, id: GuildId, founder: &Identity) {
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

    std::fs::create_dir_all(bundle).unwrap();
    copy_dir(source, &bundle.join("store"));
    let manifest = format!(
        "format = 1\nguild = \"{}\"\nfounder = \"{}\"\n",
        id.to_hex(),
        founder.author_id()
    );
    std::fs::write(bundle.join("manifest.toml"), manifest).unwrap();
    ovvc_server_core::seal_bundle(bundle, founder).unwrap();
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
        store.append_member_joined(id, "server", server).unwrap();
    }
    store.adopt_roster(id, owner).unwrap();
    root
}
