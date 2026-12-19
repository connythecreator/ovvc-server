//! Relay and guild hosting logic for the ovvc server.

pub mod config;
pub mod error;
pub mod host;
pub mod relay;

pub use config::{GuildConfig, GuildMode, ServerConfig};
pub use error::ConfigError;
pub use host::{GuildStatus, Host, HostError};
pub use relay::run_relay;
