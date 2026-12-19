//! Relay and guild hosting logic for the ovvc server.

pub mod bundle;
pub mod config;
pub mod error;
pub mod host;
pub mod import;
pub mod relay;

pub use bundle::{BUNDLE_FORMAT, BundleManifest, SignedHead, head_bytes, read_manifest};
pub use config::{GuildConfig, GuildMode, ServerConfig};
pub use error::{ConfigError, ImportError};
pub use host::{GuildStatus, Host, HostError, HostWarning, create_private_dir};
pub use import::{
    ImportReport, ensure_event_guild, import_bundle, import_bundle_with, seal_bundle,
};
pub use relay::{RelayLimits, run_relay, run_relay_with};
