use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::error::ConfigError;

/// The typed `server.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ServerConfig {
    /// Root that holds the identity and `guilds/<hex>/`.
    pub data_dir: PathBuf,
    /// Start the libp2p relay.
    #[serde(default = "default_true")]
    pub relay: bool,
    /// Multiaddrs the relay listens on.
    #[serde(default = "default_relay_listen")]
    pub relay_listen: Vec<String>,
    /// Guilds the operator declares. Guild directories on disk are the source
    /// of truth; an entry here only supplies a name, a mode or listen addrs.
    #[serde(default)]
    pub guilds: Vec<GuildConfig>,
}

/// One declared guild.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GuildConfig {
    /// Guild id as 32-byte hex.
    pub id: String,
    /// Optional display name for the CLI.
    #[serde(default)]
    pub name: Option<String>,
    /// Host a node for this guild, or only relay its traffic.
    #[serde(default)]
    pub mode: GuildMode,
    /// Node listen multiaddrs. Empty means an ephemeral port.
    #[serde(default = "default_guild_listen")]
    pub listen: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GuildMode {
    #[default]
    Hosted,
    RelayOnly,
}

impl ServerConfig {
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        toml::from_str(&text).map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source,
        })
    }

    pub fn default_for(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            relay: true,
            relay_listen: default_relay_listen(),
            guilds: Vec::new(),
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_relay_listen() -> Vec<String> {
    vec!["/ip4/0.0.0.0/tcp/7000".to_string()]
}

fn default_guild_listen() -> Vec<String> {
    vec!["/ip4/0.0.0.0/tcp/0".to_string()]
}

#[cfg(test)]
mod tests {
    use super::ServerConfig;

    #[test]
    fn defaults_apply_when_optional_keys_are_absent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.toml");
        std::fs::write(&path, "data_dir = \"/tmp/ovvc\"\n").unwrap();
        let config = ServerConfig::load(&path).unwrap();
        assert!(config.relay);
        assert_eq!(config.relay_listen, vec!["/ip4/0.0.0.0/tcp/7000"]);
        assert!(config.guilds.is_empty());
    }

    #[test]
    fn an_invalid_guild_mode_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.toml");
        let body = r#"
data_dir = "/tmp/ovvc"
[[guilds]]
id = "00"
mode = "bogus"
"#;
        std::fs::write(&path, body).unwrap();
        assert!(ServerConfig::load(&path).is_err());
    }

    #[test]
    fn a_declared_guild_gets_the_ephemeral_listen_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.toml");
        let body = r#"
data_dir = "/tmp/ovvc"
[[guilds]]
id = "00"
mode = "relay-only"
"#;
        std::fs::write(&path, body).unwrap();
        let config = ServerConfig::load(&path).unwrap();
        assert_eq!(config.guilds.len(), 1);
        assert_eq!(config.guilds[0].listen, vec!["/ip4/0.0.0.0/tcp/0"]);
        assert_eq!(config.guilds[0].mode, super::GuildMode::RelayOnly);
    }
}
