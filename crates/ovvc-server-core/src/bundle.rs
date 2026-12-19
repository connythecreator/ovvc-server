use std::path::Path;

use serde::Deserialize;

use crate::error::ImportError;

/// The only bundle format this slice accepts.
pub const BUNDLE_FORMAT: u32 = 1;

/// `<bundle>/manifest.toml`.
#[derive(Debug, Clone, Deserialize)]
pub struct BundleManifest {
    pub format: u32,
    /// Guild id as 32-byte hex.
    pub guild: String,
    /// Founder author id as 32-byte hex.
    pub founder: String,
}

pub fn read_manifest(bundle: &Path) -> Result<BundleManifest, ImportError> {
    let path = bundle.join("manifest.toml");
    let text = std::fs::read_to_string(&path).map_err(|source| ImportError::Io {
        path: path.clone(),
        source,
    })?;
    let manifest: BundleManifest = toml::from_str(&text)
        .map_err(|error| ImportError::Manifest(format!("{}: {error}", path.display())))?;
    if manifest.format != BUNDLE_FORMAT {
        return Err(ImportError::Manifest(format!(
            "unsupported bundle format {} (expected {BUNDLE_FORMAT})",
            manifest.format
        )));
    }
    Ok(manifest)
}
