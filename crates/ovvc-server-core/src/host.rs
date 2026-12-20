use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use ovvc_core::{GuildId, Identity, Storage};
use ovvc_net::Multiaddr;
use ovvc_net::node::{self, NodeConfig, NodeEvent, NodeHandle};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::config::{GuildConfig, GuildMode};

/// A point-in-time view of one hosted guild.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildStatus {
    pub id: GuildId,
    pub name: String,
    pub listening: Vec<Multiaddr>,
    pub connected: usize,
}

struct GuildEntry {
    root: PathBuf,
    name: String,
}

/// A guild directory that was left out of the host.
///
/// One broken guild must not stop the relay or every other guild from
/// starting, so the entry is skipped and reported rather than returned as a
/// fatal error. `serve` and `guild list` print these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostWarning {
    pub dir: PathBuf,
    pub reason: String,
}

/// The set of guilds under one server data directory.
///
/// The directory layout is `<data_dir>/guilds/<guild_hex>/`, and each guild
/// root is a self-contained `ovvc-store` root. A directory without the
/// founder's `RosterAdopted` marker is skipped, because starting it would put
/// the node in the legacy unauthenticated mode.
pub struct Host {
    identity: Identity,
    guilds: BTreeMap<GuildId, GuildEntry>,
    warnings: Vec<HostWarning>,
    handles: HashMap<GuildId, NodeHandle>,
    events: Option<mpsc::UnboundedSender<NodeEvent>>,
    event_task: Option<JoinHandle<()>>,
}

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error(
        "guild directory {dir} has no RosterAdopted marker for {guild}; \
         the founder must run `ovvc guild adopt-roster {guild}` before hosting"
    )]
    RosterMissing { dir: PathBuf, guild: GuildId },
    #[error("guild directory {dir} has no guild record for {guild}")]
    GuildMissing { dir: PathBuf, guild: GuildId },
    #[error("server author {server} is not a member of guild {guild} in {dir}")]
    ServerNotMember {
        dir: PathBuf,
        guild: GuildId,
        server: ovvc_core::AuthorId,
    },
    #[error("guild {0} is not known to this host")]
    UnknownGuild(GuildId),
    #[error("guild {guild} did not bind any listener on {listen:?}")]
    NoListener {
        guild: GuildId,
        listen: Vec<Multiaddr>,
    },
    #[error("reading {dir}: {source}")]
    Io {
        dir: PathBuf,
        source: std::io::Error,
    },
    #[error("store in {dir}: {source}")]
    Store {
        dir: PathBuf,
        source: ovvc_core::CoreError,
    },
    #[error("invalid listen multiaddr {address}: {source}")]
    Listen {
        address: String,
        source: libp2p::multiaddr::Error,
    },
    #[error("starting guild {guild}: {source}")]
    Node {
        guild: GuildId,
        source: anyhow::Error,
    },
}

/// Create a directory for server-private data.
///
/// A data directory holds guild logs, the roster and the server's identity
/// seed, so a directory this process creates is made 0700 on Unix. An existing
/// directory is left alone: the operator may have chosen its mode, and
/// chmodding a shared parent such as `/tmp` would be worse than the exposure.
///
/// A symlink or reparse point is refused rather than followed. `exists()` and
/// `create_dir_all()` both follow links, so a link planted in a shared parent
/// could otherwise redirect the store and make `set_permissions` chmod the
/// target.
pub fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    if let Ok(meta) = std::fs::symlink_metadata(dir) {
        return existing_private_dir(dir, &meta);
    }
    if let Some(parent) = dir.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::create_dir(dir) {
        Ok(()) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let meta = std::fs::symlink_metadata(dir)?;
            existing_private_dir(dir, &meta)
        }
        Err(error) => Err(error),
    }
}

fn existing_private_dir(dir: &Path, meta: &std::fs::Metadata) -> std::io::Result<()> {
    if meta.file_type().is_symlink() || is_reparse_point(dir) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is a symlink or reparse point", dir.display()),
        ));
    }
    if !meta.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is not a directory", dir.display()),
        ));
    }
    Ok(())
}

fn is_reparse_point(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        return std::fs::symlink_metadata(path)
            .map(|meta| meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
            .unwrap_or(false);
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

fn load_guild(path: &Path, id: GuildId, identity: &Identity) -> Result<GuildEntry, HostError> {
    let store = ovvc_store::Store::open(path).map_err(|source| HostError::Store {
        dir: path.to_path_buf(),
        source,
    })?;
    let meta = store
        .get_guild(id)
        .map_err(|source| HostError::Store {
            dir: path.to_path_buf(),
            source,
        })?
        .ok_or_else(|| HostError::GuildMissing {
            dir: path.to_path_buf(),
            guild: id,
        })?;
    if !store
        .roster_established(id)
        .map_err(|source| HostError::Store {
            dir: path.to_path_buf(),
            source,
        })?
    {
        return Err(HostError::RosterMissing {
            dir: path.to_path_buf(),
            guild: id,
        });
    }
    let server = identity.author_id();
    let members = store.list_members(id).map_err(|source| HostError::Store {
        dir: path.to_path_buf(),
        source,
    })?;
    if !members.iter().any(|member| member.author == server) {
        return Err(HostError::ServerNotMember {
            dir: path.to_path_buf(),
            guild: id,
            server,
        });
    }
    Ok(GuildEntry {
        root: path.to_path_buf(),
        name: meta.name,
    })
}

impl Host {
    pub fn open(data_dir: PathBuf, identity: Identity) -> Result<Self, HostError> {
        let guilds_dir = data_dir.join("guilds");
        create_private_dir(&guilds_dir).map_err(|source| HostError::Io {
            dir: guilds_dir.clone(),
            source,
        })?;

        let mut guilds = BTreeMap::new();
        let mut warnings = Vec::new();
        let entries = std::fs::read_dir(&guilds_dir).map_err(|source| HostError::Io {
            dir: guilds_dir.clone(),
            source,
        })?;
        for entry in entries {
            let entry = entry.map_err(|source| HostError::Io {
                dir: guilds_dir.clone(),
                source,
            })?;
            let path = entry.path();
            // A symlink could point at any store on the machine; following it
            // would host and potentially write through a directory this data
            // root does not own.
            if entry
                .file_type()
                .map(|kind| kind.is_symlink())
                .unwrap_or(false)
                || is_reparse_point(&path)
            {
                warnings.push(HostWarning {
                    dir: path,
                    reason: "guild directory is a symlink or reparse point".to_string(),
                });
                continue;
            }
            if !path.is_dir() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Ok(bytes) = hex::decode(name) else {
                continue;
            };
            let Ok(id) = GuildId::from_slice(&bytes) else {
                warnings.push(HostWarning {
                    dir: path.clone(),
                    reason: format!("{name} is not a 32-byte guild id"),
                });
                continue;
            };

            match load_guild(&path, id, &identity) {
                Ok(entry) => {
                    guilds.insert(id, entry);
                }
                Err(error) => warnings.push(HostWarning {
                    dir: path,
                    reason: error.to_string(),
                }),
            }
        }

        Ok(Self {
            identity,
            guilds,
            warnings,
            handles: HashMap::new(),
            events: None,
            event_task: None,
        })
    }

    /// Guild directories that were skipped, with the reason.
    pub fn warnings(&self) -> &[HostWarning] {
        &self.warnings
    }

    pub fn guilds(&self) -> Vec<GuildStatus> {
        self.guilds
            .iter()
            .map(|(id, entry)| {
                let (listening, connected) = match self.handles.get(id) {
                    Some(handle) => {
                        let status = handle.status();
                        (status.listening, status.connected.len())
                    }
                    None => (Vec::new(), 0),
                };
                GuildStatus {
                    id: *id,
                    name: entry.name.clone(),
                    listening,
                    connected,
                }
            })
            .collect()
    }

    pub async fn start_all(&mut self, modes: &[GuildConfig]) -> Result<(), HostError> {
        for declared in modes {
            let Some(id) = parse_guild_id(&declared.id) else {
                continue;
            };
            if !self.guilds.contains_key(&id) {
                eprintln!(
                    "warning: configured guild {} has no directory under the server data root; \
                     ignoring it until the bundle is imported",
                    declared.id
                );
            }
        }
        let ids: Vec<GuildId> = self.guilds.keys().copied().collect();
        for id in ids {
            let declared = modes
                .iter()
                .find(|guild| guild.id.eq_ignore_ascii_case(&id.to_hex()));
            if declared.map(|guild| guild.mode) == Some(GuildMode::RelayOnly) {
                continue;
            }
            let listen = match declared {
                Some(guild) => parse_listen(&guild.listen)?,
                None => Vec::new(),
            };
            if let Err(error) = self.start_guild(id, listen).await {
                let dir = self
                    .guilds
                    .get(&id)
                    .map(|entry| entry.root.clone())
                    .unwrap_or_default();
                self.warnings.push(HostWarning {
                    dir,
                    reason: format!("guild {id} did not start: {error}"),
                });
            }
        }
        Ok(())
    }

    pub async fn start_guild(
        &mut self,
        id: GuildId,
        listen: Vec<Multiaddr>,
    ) -> Result<(), HostError> {
        if self.handles.contains_key(&id) {
            return Ok(());
        }
        let root = self
            .guilds
            .get(&id)
            .ok_or(HostError::UnknownGuild(id))?
            .root
            .clone();

        let store = ovvc_store::Store::open(&root).map_err(|source| HostError::Store {
            dir: root.clone(),
            source,
        })?;
        let shared = ovvc_core::shared_storage(store);
        let mut config = NodeConfig::new(&self.identity, id, shared);
        config.listen = if listen.is_empty() {
            vec![
                "/ip4/0.0.0.0/tcp/0"
                    .parse()
                    .map_err(|source| HostError::Listen {
                        address: "0.0.0.0/tcp/0".to_string(),
                        source,
                    })?,
            ]
        } else {
            listen
        };

        let events = self.event_sender();
        let bound = config.listen.clone();
        let handle = node::start(config, events)
            .await
            .map_err(|source| HostError::Node { guild: id, source })?;

        // `start` returns before the swarm has processed its first listen
        // event, so wait briefly for the bound addresses the CLI prints.
        for _ in 0..100 {
            if !handle.status().listening.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        if handle.status().listening.is_empty() {
            handle.shutdown();
            return Err(HostError::NoListener {
                guild: id,
                listen: bound,
            });
        }

        self.handles.insert(id, handle);
        Ok(())
    }

    pub async fn shutdown(mut self) {
        for handle in self.handles.values() {
            handle.shutdown();
        }
        self.handles.clear();
        self.events = None;
        if let Some(task) = self.event_task.take() {
            task.abort();
        }
    }

    fn event_sender(&mut self) -> mpsc::UnboundedSender<NodeEvent> {
        if self.events.is_none() {
            let (tx, mut rx) = mpsc::unbounded_channel();
            self.event_task = Some(tokio::spawn(
                async move { while rx.recv().await.is_some() {} },
            ));
            self.events = Some(tx);
        }
        self.events
            .as_ref()
            .expect("event channel was just created")
            .clone()
    }
}

fn parse_guild_id(value: &str) -> Option<GuildId> {
    let bytes = hex::decode(value).ok()?;
    GuildId::from_slice(&bytes).ok()
}

fn parse_listen(addresses: &[String]) -> Result<Vec<Multiaddr>, HostError> {
    addresses
        .iter()
        .map(|address| {
            address.parse().map_err(|source| HostError::Listen {
                address: address.clone(),
                source,
            })
        })
        .collect()
}

#[cfg(test)]
mod dir_mode_tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    fn a_new_guilds_directory_is_private() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        Host::open(data.clone(), Identity::from_seed([1; 32])).unwrap();
        let mode = std::fs::metadata(data.join("guilds"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    #[cfg(unix)]
    fn an_existing_directory_keeps_its_mode() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let guilds = dir.path().join("guilds");
        std::fs::create_dir(&guilds).unwrap();
        std::fs::set_permissions(&guilds, std::fs::Permissions::from_mode(0o755)).unwrap();
        create_private_dir(&guilds).unwrap();
        let mode = std::fs::metadata(&guilds).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
    }
}

#[cfg(test)]
mod data_dir_link_tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    fn a_symlinked_directory_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(create_private_dir(&link).is_err());
    }
}
