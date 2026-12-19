use std::path::PathBuf;

use ovvc_core::{AuthorId, GuildId};

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("reading config {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("parsing config {path}: {source}")]
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("reading {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("bundle manifest: {0}")]
    Manifest(String),
    #[error("bundle guild {manifest} does not match the stored guild {actual}")]
    GuildMismatch { manifest: String, actual: String },
    #[error("bundle founder {manifest} does not match the stored founder {actual}")]
    FounderMismatch { manifest: String, actual: String },
    #[error("event for guild {found} appeared while importing guild {expected}")]
    EventGuild { expected: GuildId, found: GuildId },
    #[error(
        "bundle has no RosterAdopted marker; the owner must run \
         `ovvc guild adopt-roster <guild>` before export"
    )]
    RosterMissing,
    #[error("server author {server} is not a member of guild {guild}; add it before export")]
    ServerNotMember { guild: GuildId, server: AuthorId },
    #[error("destination {path} already holds a guild")]
    DestinationExists { path: PathBuf },
    #[error("parity batch {batch}: {detail}")]
    Parity { batch: u64, detail: String },
    #[error("unsafe bundle at {path}: {reason}")]
    UnsafeBundle { path: PathBuf, reason: String },
    #[error("store: {0}")]
    Store(#[from] ovvc_core::CoreError),
}
