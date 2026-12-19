use std::path::Path;

use ovvc_core::{EventId, GuildId, Identity};
use serde::{Deserialize, Serialize};

use crate::error::ImportError;

/// The bundle manifest version this server writes and accepts.
///
/// Version 2 adds the founder-signed head. A version 1 manifest is still
/// readable so `guild seal` can upgrade it, but `import_bundle` refuses it.
pub const BUNDLE_FORMAT: u32 = 2;

const HEAD_DOMAIN: &[u8] = b"ovvc/bundle-head/v2\0";

/// The largest manifest this server accepts.
pub const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

/// The largest bundle store, summed over every file.
pub const MAX_BUNDLE_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// The largest parity shard file.
pub const MAX_SHARD_BYTES: u64 = 16 * 1024 * 1024;

/// The largest number of events one import will replay.
pub const MAX_IMPORT_EVENTS: u64 = 1_000_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BundleManifest {
    pub format: u32,
    /// Guild id as 32-byte hex.
    pub guild: String,
    /// Founder author id as 32-byte hex.
    pub founder: String,
    /// Number of events in the sealed log.
    #[serde(default)]
    pub event_count: Option<u64>,
    /// Lamport value of the last event in the sealed log.
    #[serde(default)]
    pub head_lamport: Option<u64>,
    /// Event id of the last event in the sealed log.
    #[serde(default)]
    pub head_event: Option<String>,
    /// Ed25519 signature by the founder over [`head_bytes`].
    #[serde(default)]
    pub signature: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SignedHead {
    pub event_count: u64,
    pub lamport: u64,
    pub event: EventId,
    pub signature: Vec<u8>,
}

/// The exact bytes a founder signs for a bundle head.
pub fn head_bytes(guild: GuildId, event_count: u64, lamport: u64, event: EventId) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEAD_DOMAIN.len() + 32 + 8 + 8 + 32);
    out.extend_from_slice(HEAD_DOMAIN);
    out.extend_from_slice(guild.as_bytes());
    out.extend_from_slice(&event_count.to_be_bytes());
    out.extend_from_slice(&lamport.to_be_bytes());
    out.extend_from_slice(event.as_bytes());
    out
}

impl BundleManifest {
    /// Parse the signed head, refusing a manifest that is not version 2.
    pub fn signed_head(&self) -> Result<SignedHead, ImportError> {
        if self.format != BUNDLE_FORMAT {
            return Err(ImportError::UnsignedBundle);
        }
        let event_count = self
            .event_count
            .ok_or_else(|| ImportError::Manifest("manifest has no event_count".to_string()))?;
        let lamport = self
            .head_lamport
            .ok_or_else(|| ImportError::Manifest("manifest has no head_lamport".to_string()))?;
        let event = parse_event(
            self.head_event
                .as_deref()
                .ok_or_else(|| ImportError::Manifest("manifest has no head_event".to_string()))?,
        )?;
        let signature = hex::decode(
            self.signature
                .as_deref()
                .ok_or_else(|| ImportError::Manifest("manifest has no signature".to_string()))?,
        )
        .map_err(|error| ImportError::Manifest(format!("invalid head signature: {error}")))?;
        Ok(SignedHead {
            event_count,
            lamport,
            event,
            signature,
        })
    }
}

pub fn read_manifest(bundle: &Path) -> Result<BundleManifest, ImportError> {
    let path = bundle.join("manifest.toml");
    let text = read_regular(&path, MAX_MANIFEST_BYTES)?;
    toml::from_str(&text)
        .map_err(|error| ImportError::Manifest(format!("{}: {error}", path.display())))
}

/// Read a regular file with an upper bound.
///
/// A bundle is untrusted. A symlink can redirect the read, a FIFO can block it
/// forever, and a sparse file can force an allocation as large as its declared
/// length, so all three are refused before the bytes are read.
pub fn read_regular(path: &Path, max_bytes: u64) -> Result<String, ImportError> {
    let meta = std::fs::symlink_metadata(path).map_err(|source| ImportError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if !meta.file_type().is_file() {
        return Err(ImportError::NotRegular {
            path: path.to_path_buf(),
            reason: "not a regular file".to_string(),
        });
    }
    if meta.len() > max_bytes {
        return Err(ImportError::TooLarge {
            detail: format!(
                "{} is {} bytes, over the {} byte limit",
                path.display(),
                meta.len(),
                max_bytes
            ),
        });
    }
    std::fs::read_to_string(path).map_err(|source| ImportError::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// Sum every regular file under `root` and refuse a bundle over `max_bytes`.
pub fn check_bundle_size(root: &Path, max_bytes: u64) -> Result<(), ImportError> {
    fn walk(dir: &Path, total: &mut u64, max: u64) -> Result<(), ImportError> {
        let entries = std::fs::read_dir(dir).map_err(|source| ImportError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        for entry in entries {
            let entry = entry.map_err(|source| ImportError::Io {
                path: dir.to_path_buf(),
                source,
            })?;
            let meta = entry.metadata().map_err(|source| ImportError::Io {
                path: entry.path(),
                source,
            })?;
            if meta.is_dir() {
                walk(&entry.path(), total, max)?;
            } else if meta.is_file() {
                *total = total.saturating_add(meta.len());
                if *total > max {
                    return Err(ImportError::TooLarge {
                        detail: format!("{} exceeds the {} byte bundle limit", dir.display(), max),
                    });
                }
            }
        }
        Ok(())
    }

    let mut total = 0;
    walk(root, &mut total, max_bytes)
}

pub fn write_manifest(bundle: &Path, manifest: &BundleManifest) -> Result<(), ImportError> {
    let path = bundle.join("manifest.toml");
    let text = toml::to_string(manifest)
        .map_err(|error| ImportError::Manifest(format!("{}: {error}", path.display())))?;
    std::fs::write(&path, text).map_err(|source| ImportError::Io { path, source })
}

/// Sign and write a version 2 manifest for a bundle.
pub fn seal(
    bundle: &Path,
    founder: &Identity,
    guild: GuildId,
    event_count: u64,
    lamport: u64,
    event: EventId,
) -> Result<(), ImportError> {
    let signature = founder.sign_bytes(&head_bytes(guild, event_count, lamport, event));
    let manifest = BundleManifest {
        format: BUNDLE_FORMAT,
        guild: guild.to_hex(),
        founder: founder.author_id().to_hex(),
        event_count: Some(event_count),
        head_lamport: Some(lamport),
        head_event: Some(event.to_hex()),
        signature: Some(hex::encode(signature)),
    };
    write_manifest(bundle, &manifest)
}

fn parse_event(value: &str) -> Result<EventId, ImportError> {
    let bytes = hex::decode(value)
        .map_err(|error| ImportError::Manifest(format!("invalid head event: {error}")))?;
    EventId::from_slice(&bytes)
        .map_err(|error| ImportError::Manifest(format!("invalid head event: {error}")))
}
