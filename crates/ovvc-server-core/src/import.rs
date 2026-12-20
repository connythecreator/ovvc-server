use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ovvc_core::{AuthorId, EventId, GuildId, Identity, SignedEvent, Storage, SyncCursor};
use ovvc_erasure::{Shard, ShardManifest, reconstruct};
use serde::{Deserialize, Serialize};

use crate::bundle::{
    MAX_BUNDLE_BYTES, MAX_IMPORT_EVENTS, MAX_MANIFEST_BYTES, MAX_SHARD_BYTES, check_bundle_size,
    head_bytes, read_manifest, read_regular,
};
use crate::error::ImportError;

/// How long one import may spend replaying the source store.
const REPLAY_DEADLINE: Duration = Duration::from_secs(600);

#[derive(Debug)]
pub struct ImportReport {
    pub guild: GuildId,
    pub events: usize,
    pub parity_checked: bool,
}

#[derive(Debug, Deserialize)]
struct ParityManifest {
    guild: String,
    batch: u64,
    k: u8,
    n: u8,
    total_bytes: u64,
    content_blake3: String,
    shard_blake3: Vec<String>,
    merkle_root: String,
}

/// Import one guild from an owner-produced bundle into `data_dir/guilds`.
///
/// The replay goes into a temporary directory that is renamed into place only
/// after every check passes, so a refused bundle leaves no partial guild.
pub fn import_bundle(
    bundle: &Path,
    data_dir: &Path,
    server_author: AuthorId,
) -> Result<ImportReport, ImportError> {
    import_bundle_with(bundle, data_dir, server_author, None, None)
}

/// Import a bundle with the expectations the operator supplied.
///
/// `expected_guild` is checked before the source is opened, so a mistyped
/// `--guild` cannot create a directory for the wrong guild. `expected_head`
/// lets an operator on a fresh data directory pin the head they trust from
/// another member: an older but validly signed bundle is then refused.
pub fn import_bundle_with(
    bundle: &Path,
    data_dir: &Path,
    server_author: AuthorId,
    expected_guild: Option<GuildId>,
    expected_head: Option<EventId>,
) -> Result<ImportReport, ImportError> {
    import_bundle_impl(
        bundle,
        data_dir,
        server_author,
        expected_guild,
        expected_head,
    )
}

fn import_bundle_impl(
    bundle: &Path,
    data_dir: &Path,
    server_author: AuthorId,
    expected_guild: Option<GuildId>,
    expected_head: Option<EventId>,
) -> Result<ImportReport, ImportError> {
    let manifest = read_manifest(bundle)?;
    let signed = manifest.signed_head()?;
    let parity_root = bundle.join("parity");
    if std::fs::symlink_metadata(&parity_root).is_ok() {
        reject_links(&parity_root, "bundle parity")?;
    }
    let guild = parse_guild(&manifest.guild)?;
    let founder = parse_author(&manifest.founder)?;

    if let Some(expected) = expected_guild
        && guild != expected
    {
        return Err(ImportError::GuildFlag {
            expected,
            found: guild,
        });
    }
    if let Some(expected) = expected_head
        && signed.event != expected
    {
        return Err(ImportError::HeadMismatch {
            detail: format!(
                "bundle head {} does not match the expected head {expected}",
                signed.event
            ),
        });
    }

    let source_root = bundle.join("store");
    reject_links(&source_root, "bundle store")?;
    check_bundle_size(&source_root, MAX_BUNDLE_BYTES)?;
    let source = ovvc_store::Store::open(&source_root)?;
    let stored = source
        .get_guild(guild)?
        .ok_or_else(|| ImportError::GuildMismatch {
            manifest: manifest.guild.clone(),
            actual: "not present in bundle".to_string(),
        })?;
    if stored.founder != founder {
        return Err(ImportError::FounderMismatch {
            manifest: manifest.founder.clone(),
            actual: stored.founder.to_hex(),
        });
    }

    // The founder signs the head, so a truncated log cannot carry a valid
    // signature for the head it actually has. Check the signature before the
    // replay, and the replay's head against it afterwards.
    if !founder.verify(
        &head_bytes(guild, signed.event_count, signed.lamport, signed.event),
        &signed.signature,
    ) {
        return Err(ImportError::HeadSignature);
    }

    crate::host::create_private_dir(data_dir).map_err(|source| ImportError::Io {
        path: data_dir.to_path_buf(),
        source,
    })?;
    let guilds_dir = data_dir.join("guilds");
    crate::host::create_private_dir(&guilds_dir).map_err(|source| ImportError::Io {
        path: guilds_dir.clone(),
        source,
    })?;
    reap_stale_temps(&guilds_dir);
    let final_dir = guilds_dir.join(guild.to_hex());
    if final_dir.exists() {
        return Err(ImportError::DestinationExists { path: final_dir });
    }

    // A unique name per attempt, so two concurrent imports never share a
    // staging directory, and a leftover from a killed process is reaped above.
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let temp = guilds_dir.join(format!(
        ".tmp-{}-{}-{nonce}",
        guild.to_hex(),
        std::process::id()
    ));
    let mut guard = TempDirGuard::new(temp.clone());
    let mut dest = ovvc_store::Store::open(&temp)?;

    let mut cursor = SyncCursor::start();
    let mut events = 0usize;
    let mut log = Vec::new();
    let mut replay_count = 0u64;
    let mut head_lamport = 0u64;
    let mut head_event = None;
    let deadline = Instant::now() + REPLAY_DEADLINE;
    loop {
        let page = source.events_after(guild, cursor, 500, 8 * 1024 * 1024)?;
        if page.events.is_empty() {
            break;
        }
        for event in &page.events {
            if replay_count >= MAX_IMPORT_EVENTS || Instant::now() > deadline {
                return Err(ImportError::TooLarge {
                    detail: format!(
                        "replay exceeded {MAX_IMPORT_EVENTS} events or {REPLAY_DEADLINE:?}"
                    ),
                });
            }
            ensure_event_guild(event, guild)?;
            log.extend_from_slice(event.id()?.as_bytes());
            if dest.import_event(event.clone())? {
                events += 1;
            }
            replay_count += 1;
            head_lamport = event.body.lamport;
            head_event = Some(event.id()?);
        }
        cursor = SyncCursor::after(page.events.last().expect("non-empty page"))?;
        if !page.more {
            break;
        }
    }

    if replay_count != signed.event_count
        || head_lamport != signed.lamport
        || head_event != Some(signed.event)
    {
        return Err(ImportError::HeadMismatch {
            detail: format!(
                "bundle has {replay_count} event(s) ending at lamport {head_lamport} ({head_event:?}), signed head has {} at {} ({})",
                signed.event_count, signed.lamport, signed.event
            ),
        });
    }

    // A server that already accepted this guild's head must not accept an
    // older signed head, even if the guild directory was removed.
    let head_path = data_dir
        .join("heads")
        .join(format!("{}.toml", guild.to_hex()));
    if let Some(previous) = read_head(&head_path)?
        && (signed.event_count < previous.event_count || signed.lamport < previous.head_lamport)
    {
        return Err(ImportError::Rollback);
    }

    if !dest.roster_established(guild)? || dest.roster_adoption(guild)?.is_none() {
        return Err(ImportError::RosterMissing);
    }
    let members = dest.list_members(guild)?;
    if !members.iter().any(|member| member.author == server_author) {
        return Err(ImportError::ServerNotMember {
            guild,
            server: server_author,
        });
    }

    // Parity is bound to the imported log: the shards reconstruct to the
    // concatenated event ids, whose BLAKE3 is the manifest's content hash.
    let log_digest = blake3::hash(&log).to_hex().to_string();
    let parity_checked = verify_parity(bundle, guild, &log, &log_digest)?;

    // Serialize imports of one guild and record the accepted head before the
    // guild becomes visible. A crash between the two would otherwise leave a
    // hosted guild with no rollback record, and deleting that directory would
    // drop the guard entirely.
    let heads_dir = data_dir.join("heads");
    crate::host::create_private_dir(&heads_dir).map_err(|source| ImportError::Io {
        path: heads_dir.clone(),
        source,
    })?;
    let _lock = ImportLock::acquire(heads_dir.join(format!("{}.lock", guild.to_hex())))?;
    if let Some(previous) = read_head(&head_path)?
        && (signed.event_count < previous.event_count || signed.lamport < previous.head_lamport)
    {
        return Err(ImportError::Rollback);
    }
    write_head(
        &head_path,
        &HeadRecord {
            event_count: signed.event_count,
            head_lamport: signed.lamport,
            head_event: signed.event.to_hex(),
        },
    )?;

    drop(dest);
    std::fs::rename(&temp, &final_dir).map_err(|source| ImportError::Io {
        path: final_dir.clone(),
        source,
    })?;
    guard.disarm();

    Ok(ImportReport {
        guild,
        events,
        parity_checked,
    })
}

/// Sign a bundle's manifest with its founder's identity.
///
/// The owner runs this on their own machine. The server never holds the
/// founder's key; this is a local preparation step.
pub fn seal_bundle(bundle: &Path, founder: &Identity) -> Result<(), ImportError> {
    let manifest = read_manifest(bundle)?;
    let guild = parse_guild(&manifest.guild)?;
    let source_root = bundle.join("store");
    reject_links(&source_root, "bundle store")?;
    check_bundle_size(&source_root, MAX_BUNDLE_BYTES)?;
    let source = ovvc_store::Store::open(&source_root)?;
    let stored = source
        .get_guild(guild)?
        .ok_or_else(|| ImportError::GuildMismatch {
            manifest: manifest.guild.clone(),
            actual: "not present in bundle".to_string(),
        })?;
    if stored.founder != founder.author_id() {
        return Err(ImportError::FounderMismatch {
            manifest: founder.author_id().to_hex(),
            actual: stored.founder.to_hex(),
        });
    }
    let (count, lamport, event) = replay_head(&source, guild)?;
    crate::bundle::seal(bundle, founder, guild, count, lamport, event)
}

/// The event count, lamport and id of the last event in a guild log.
fn replay_head(
    source: &ovvc_store::Store,
    guild: GuildId,
) -> Result<(u64, u64, EventId), ImportError> {
    let mut cursor = SyncCursor::start();
    let mut count = 0u64;
    let mut last = None;
    loop {
        let page = source.events_after(guild, cursor, 500, 8 * 1024 * 1024)?;
        if page.events.is_empty() {
            break;
        }
        for event in &page.events {
            count += 1;
            last = Some((event.body.lamport, event.id()?));
        }
        cursor = SyncCursor::after(page.events.last().expect("non-empty page"))?;
        if !page.more {
            break;
        }
    }
    let (lamport, event) = last.ok_or_else(|| ImportError::HeadMismatch {
        detail: "bundle store has no events".to_string(),
    })?;
    Ok((count, lamport, event))
}

#[derive(Debug, Serialize, Deserialize)]
struct HeadRecord {
    event_count: u64,
    head_lamport: u64,
    head_event: String,
}

fn read_head(path: &Path) -> Result<Option<HeadRecord>, ImportError> {
    match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text)
            .map(Some)
            .map_err(|error| ImportError::Manifest(format!("{}: {error}", path.display()))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(ImportError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn write_head(path: &Path, record: &HeadRecord) -> Result<(), ImportError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| ImportError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let text = toml::to_string(record)
        .map_err(|error| ImportError::Manifest(format!("{}: {error}", path.display())))?;
    let temp = path.with_extension("tmp");
    std::fs::write(&temp, text).map_err(|source| ImportError::Io {
        path: temp.clone(),
        source,
    })?;
    std::fs::rename(&temp, path).map_err(|source| ImportError::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// Reject an event whose signed body names a guild other than the one being
/// imported. `events_after` filters by the store index, but the body is the
/// authority, and a tampered store can return a validly signed event for
/// another guild.
pub fn ensure_event_guild(event: &SignedEvent, guild: GuildId) -> Result<(), ImportError> {
    if event.body.guild_id != guild {
        return Err(ImportError::EventGuild {
            expected: guild,
            found: event.body.guild_id,
        });
    }
    Ok(())
}

/// Reject a source store that contains a symlink, junction, FIFO or socket.
///
/// The bundle is a plain directory tree. `Store::open` follows a symlinked
/// root or index, chmods the target and writes through it, so the check runs
/// before the store is opened.
fn reject_links(path: &Path, label: &str) -> Result<(), ImportError> {
    let meta = std::fs::symlink_metadata(path).map_err(|source| ImportError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let file_type = meta.file_type();
    if file_type.is_symlink() {
        return Err(ImportError::UnsafeBundle {
            path: path.to_path_buf(),
            reason: format!("{label} is a symlink"),
        });
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(ImportError::UnsafeBundle {
                path: path.to_path_buf(),
                reason: format!("{label} is a reparse point"),
            });
        }
    }
    if file_type.is_dir() {
        let entries = std::fs::read_dir(path).map_err(|source| ImportError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        for entry in entries {
            let entry = entry.map_err(|source| ImportError::Io {
                path: path.to_path_buf(),
                source,
            })?;
            reject_links(&entry.path(), label)?;
        }
    } else if !file_type.is_file() {
        return Err(ImportError::UnsafeBundle {
            path: path.to_path_buf(),
            reason: format!("{label} is not a regular file or directory"),
        });
    }
    Ok(())
}

/// Read one parity shard, refusing a non-regular file or one over the cap.
///
/// A missing shard is not an error here: reconstruction can proceed with any
/// `k` of the shards, and the parity check reports a shortage itself.
fn read_shard(path: &Path) -> Result<Option<Vec<u8>>, ImportError> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(ImportError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    if !meta.file_type().is_file() {
        return Err(ImportError::UnsafeBundle {
            path: path.to_path_buf(),
            reason: "parity shard is not a regular file".to_string(),
        });
    }
    if meta.len() > MAX_SHARD_BYTES {
        return Err(ImportError::TooLarge {
            detail: format!(
                "{} is {} bytes, over the {} byte shard limit",
                path.display(),
                meta.len(),
                MAX_SHARD_BYTES
            ),
        });
    }
    let bytes = std::fs::read(path).map_err(|source| ImportError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(Some(bytes))
}

/// Remove staging directories left behind by a killed import.
///
/// The staging name is unique per attempt, so anything old enough to be
/// abandoned is safe to delete; a live import is younger than the cutoff.
fn reap_stale_temps(guilds_dir: &Path) {
    const STALE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);
    let Ok(entries) = std::fs::read_dir(guilds_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let is_staging = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(".tmp-"));
        if !is_staging {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        let stale = meta
            .modified()
            .ok()
            .and_then(|modified| SystemTime::now().duration_since(modified).ok())
            .is_some_and(|age| age > STALE_AFTER);
        if stale {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

fn parse_guild(value: &str) -> Result<GuildId, ImportError> {
    let bytes = hex::decode(value)
        .map_err(|error| ImportError::Manifest(format!("invalid guild id {value}: {error}")))?;
    GuildId::from_slice(&bytes)
        .map_err(|error| ImportError::Manifest(format!("invalid guild id {value}: {error}")))
}

fn parse_author(value: &str) -> Result<AuthorId, ImportError> {
    let bytes = hex::decode(value)
        .map_err(|error| ImportError::Manifest(format!("invalid founder id {value}: {error}")))?;
    AuthorId::from_slice(&bytes)
        .map_err(|error| ImportError::Manifest(format!("invalid founder id {value}: {error}")))
}

fn verify_parity(
    bundle: &Path,
    guild: GuildId,
    log: &[u8],
    log_digest: &str,
) -> Result<bool, ImportError> {
    let parity_dir = bundle.join("parity");
    if !parity_dir.is_dir() {
        return Ok(false);
    }
    let entries = std::fs::read_dir(&parity_dir).map_err(|source| ImportError::Io {
        path: parity_dir.clone(),
        source,
    })?;
    let mut checked = false;
    for entry in entries {
        let entry = entry.map_err(|source| ImportError::Io {
            path: parity_dir.clone(),
            source,
        })?;
        let path = entry.path();
        if path.is_dir() {
            verify_parity_batch(&path, guild, log, log_digest)?;
            checked = true;
        }
    }
    Ok(checked)
}

fn verify_parity_batch(
    dir: &Path,
    guild: GuildId,
    log: &[u8],
    log_digest: &str,
) -> Result<(), ImportError> {
    let manifest_path = dir.join("manifest.toml");
    let text =
        read_regular(&manifest_path, MAX_MANIFEST_BYTES).map_err(|error| ImportError::Parity {
            batch: 0,
            detail: error.to_string(),
        })?;
    let manifest: ParityManifest = toml::from_str(&text).map_err(|error| ImportError::Parity {
        batch: 0,
        detail: format!("{}: {error}", manifest_path.display()),
    })?;
    let batch = manifest.batch;

    if manifest.content_blake3 != log_digest {
        return Err(ImportError::Parity {
            batch,
            detail: "parity content does not match the imported event log".to_string(),
        });
    }

    if manifest.guild != guild.to_hex() {
        return Err(ImportError::Parity {
            batch,
            detail: format!(
                "batch guild {} does not match {}",
                manifest.guild,
                guild.to_hex()
            ),
        });
    }
    if manifest.shard_blake3.len() != manifest.n as usize {
        return Err(ImportError::Parity {
            batch,
            detail: format!(
                "{} shard hashes for n={}",
                manifest.shard_blake3.len(),
                manifest.n
            ),
        });
    }

    let mut shard_hashes = Vec::with_capacity(manifest.shard_blake3.len());
    for value in &manifest.shard_blake3 {
        shard_hashes.push(decode_hash(value, batch, "shard hash")?);
    }
    let merkle_root = decode_hash(&manifest.merkle_root, batch, "merkle root")?;

    let shard_manifest = ShardManifest {
        guild_id: *guild.as_bytes(),
        batch_id: batch,
        k: manifest.k,
        n: manifest.n,
        total_bytes: manifest.total_bytes,
        shard_hashes,
        merkle_root,
    };
    if !shard_manifest.merkle_root_matches() {
        return Err(ImportError::Parity {
            batch,
            detail: "merkle root does not match the shard hashes".to_string(),
        });
    }

    let mut shards: Vec<Option<Shard>> = vec![None; manifest.n as usize];
    for (index, slot) in shards.iter_mut().enumerate() {
        let path = dir.join(format!("shard-{index}.bin"));
        if let Some(bytes) = read_shard(&path)? {
            *slot = Some(Shard {
                index: index as u8,
                bytes,
            });
        }
    }

    let bytes = reconstruct(&shard_manifest, &shards).map_err(|error| ImportError::Parity {
        batch,
        detail: error.to_string(),
    })?;
    if bytes.as_slice() != log {
        return Err(ImportError::Parity {
            batch,
            detail: "reconstructed content differs from the imported event log".to_string(),
        });
    }
    let got = blake3::hash(&bytes).to_hex().to_string();
    if got != manifest.content_blake3 {
        return Err(ImportError::Parity {
            batch,
            detail: format!(
                "content hash {got} does not match {}",
                manifest.content_blake3
            ),
        });
    }
    Ok(())
}

fn decode_hash(value: &str, batch: u64, what: &str) -> Result<[u8; 32], ImportError> {
    let bytes = hex::decode(value).map_err(|error| ImportError::Parity {
        batch,
        detail: format!("{what}: {error}"),
    })?;
    bytes
        .as_slice()
        .try_into()
        .map_err(|_| ImportError::Parity {
            batch,
            detail: format!("{what} is not 32 bytes"),
        })
}

struct TempDirGuard {
    path: PathBuf,
    armed: bool,
}

impl TempDirGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

/// One import at a time per guild.
///
/// The lock is a `create_new` file beside the rollback record. A process
/// killed mid-import leaves it behind, so a lock older than an hour is broken
/// once; a live import is bounded by the replay deadline.
struct ImportLock {
    path: PathBuf,
}

impl ImportLock {
    fn acquire(path: PathBuf) -> Result<Self, ImportError> {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => Ok(Self { path }),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let stale = std::fs::metadata(&path)
                    .and_then(|meta| meta.modified())
                    .ok()
                    .and_then(|modified| SystemTime::now().duration_since(modified).ok())
                    .is_some_and(|age| age > Duration::from_secs(60 * 60));
                if stale {
                    let _ = std::fs::remove_file(&path);
                    if std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&path)
                        .is_ok()
                    {
                        return Ok(Self { path });
                    }
                }
                Err(ImportError::Busy(path))
            }
            Err(source) => Err(ImportError::Io { path, source }),
        }
    }
}

impl Drop for ImportLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
