//! Release sync: zip download + manifest verify + the release state machine.
//!
//! Port of TS `sync/release.rs`. Owns the persisted release cache
//! (`release_meta.json`), the download-and-validate pipeline, and the
//! up-to-date / offline-fallback / anti-downgrade decision tree. All archive
//! mutations run under the `.release.lock` directory lease in the archives
//! directory.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::activation::{with_archive_activation_lock, LockTiming};
use super::discovery::{check_latest_release, parse_release_suffix, tag_suffix};
use super::primitives::{
    atomic_write_json_async, now_iso, now_ms, parse_iso_ms, random_suffix, StagedJsonFile,
};
use super::transport::Transport;
use super::types::{ReleaseSpec, SyncError, SyncResult, SyncStatus, CACHE_TTL_SECONDS};
use crate::sync::transport::TransportError;

const DEFAULT_ASSET_TIMEOUT_MS: u64 = 120_000;
const DISCOVERY_TIMEOUT_MS: u64 = 10_000;

#[derive(Clone)]
struct CacheMeta {
    repo: String,
    branch: String,
    commit_sha: String,
    fetched_at: String,
    files: Vec<String>,
}

fn release_cache_path(spec: &ReleaseSpec) -> PathBuf {
    spec.local_zip
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("release_meta.json")
}

/// `loadReleaseMeta`: accepts the snake_case wire format and the camelCase
/// historical fields; any missing/invalid field rejects the whole cache.
fn load_release_meta(spec: &ReleaseSpec) -> Option<CacheMeta> {
    let text = std::fs::read_to_string(release_cache_path(spec)).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    let repo = value.get("repo")?.as_str()?.to_string();
    let branch = value.get("branch")?.as_str()?.to_string();
    let commit_sha = value
        .get("commit_sha")
        .or_else(|| value.get("commitSha"))?
        .as_str()?
        .to_string();
    let fetched_at = value
        .get("fetched_at")
        .or_else(|| value.get("fetchedAt"))?
        .as_str()?
        .to_string();
    if repo.is_empty() || branch.is_empty() || commit_sha.is_empty() || fetched_at.is_empty() {
        return None;
    }
    let files = value
        .get("files")?
        .as_array()?
        .iter()
        .filter_map(|f| f.as_str().map(str::to_string))
        .collect();
    Some(CacheMeta {
        repo,
        branch,
        commit_sha,
        fetched_at,
        files,
    })
}

fn release_meta_value(meta: &CacheMeta) -> Value {
    json!({
        "repo": meta.repo,
        "branch": meta.branch,
        "commit_sha": meta.commit_sha,
        "fetched_at": meta.fetched_at,
        "files": meta.files,
    })
}

async fn save_release_meta(spec: &ReleaseSpec, meta: &CacheMeta) -> Result<(), SyncError> {
    atomic_write_json_async(release_cache_path(spec), release_meta_value(meta)).await
}

fn cache_is_fresh(cache: &CacheMeta) -> bool {
    match parse_iso_ms(&cache.fetched_at) {
        Some(fetched) => (now_ms() as i128 - fetched) < (CACHE_TTL_SECONDS as i128 * 1000),
        None => false,
    }
}

/// `releaseUpToDate`: tuple-aware comparison. Newer upstream means stale;
/// equal or older upstream means up to date (an older upstream is refused
/// loudly). Either side unparseable → plain string equality.
fn release_up_to_date(local_sha: &str, upstream_sha: &str) -> bool {
    let local = parse_release_suffix(local_sha);
    let upstream = parse_release_suffix(upstream_sha);
    match (local, upstream) {
        (Some(local), Some(upstream)) => {
            if local.version_id != upstream.version_id {
                if upstream.version_id > local.version_id {
                    return false;
                }
                eprintln!(
                    "[sync] upstream {upstream_sha} is not newer than installed {local_sha}; refusing downgrade"
                );
                return true;
            }
            if upstream.revision > local.revision {
                return false;
            }
            if upstream.revision < local.revision {
                eprintln!(
                    "[sync] upstream {upstream_sha} is not newer than installed {local_sha}; refusing downgrade"
                );
            }
            true
        }
        _ => local_sha == upstream_sha,
    }
}

fn zip_basename(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// `releaseZipError`: None when the zip is valid; otherwise why it is not.
fn release_zip_error(spec: &ReleaseSpec) -> Option<String> {
    if !spec.local_zip.is_file() {
        return Some("zip file is missing".to_string());
    }
    match crate::sync::validation::zip_missing_entries(&spec.local_zip, &spec.validator) {
        Ok(missing) if missing.is_empty() => None,
        Ok(missing) => Some(
            missing
                .iter()
                .take(10)
                .cloned()
                .collect::<Vec<_>>()
                .join("; "),
        ),
        Err(err) => Some(format!(
            "{} is not a valid zip: {err}",
            zip_basename(&spec.local_zip)
        )),
    }
}

/// RAII cleanup guard for an unrenamed temporary file so future cancellation
/// at any `.await` point (including async metadata staging) never leaks large
/// downloaded archives on disk.
struct TempFileGuard(Option<PathBuf>);

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    fn path(&self) -> &Path {
        self.0.as_deref().expect("temp file guard still armed")
    }

    fn disarm(&mut self) -> PathBuf {
        self.0.take().expect("temp file guard already disarmed")
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

const ROLLBACK_FAILED_PREFIX: &str = "release publication rollback failed";

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct RollbackJournal {
    backup: Option<String>,
    previous_zip_sha256: Option<String>,
    previous_meta_sha256: Option<String>,
    target_meta_sha256: String,
    target_zip_sha256: String,
}

fn rollback_journal_path(local_zip: &Path) -> PathBuf {
    let dir = local_zip
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    dir.join(format!(
        ".{}.rollback-pending.json",
        zip_basename(local_zip)
    ))
}

fn rollback_backup_prefix(local_zip: &Path) -> String {
    format!(".{}.rollback-", zip_basename(local_zip))
}

/// Strictly match only backups generated by this writer:
/// `.<zip_basename>.rollback-<32-lowercase-hex-rfc4122-uuidv4>.bak`.
fn is_rollback_backup_name(local_zip: &Path, name: &str) -> bool {
    let prefix = rollback_backup_prefix(local_zip);
    let Some(rest) = name.strip_prefix(&prefix) else {
        return false;
    };
    let Some(suffix) = rest.strip_suffix(".bak") else {
        return false;
    };
    suffix.len() == 32
        && suffix
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && uuid::Uuid::parse_str(suffix).is_ok_and(|id| {
            id.get_version() == Some(uuid::Version::Random)
                && id.get_variant() == uuid::Variant::RFC4122
        })
}

#[cfg(unix)]
fn sync_parent_dir(path: &Path) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
fn sync_parent_dir(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

async fn sync_parent_dir_async(path: &Path) -> std::io::Result<()> {
    let owned = path.to_path_buf();
    tokio::task::spawn_blocking(move || sync_parent_dir(&owned))
        .await
        .map_err(|e| std::io::Error::other(format!("directory sync worker failed: {e}")))?
}

fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b)) {
            (Ok(ma), Ok(mb)) => ma.dev() == mb.dev() && ma.ino() == mb.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (a, b);
        false
    }
}

fn hash_file_io(path: &Path) -> std::io::Result<String> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = crate::storage::digest::Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finish())
}

fn hash_file_optional(path: &Path) -> std::io::Result<Option<String>> {
    match hash_file_io(path) {
        Ok(digest) => Ok(Some(digest)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

fn sha256_bytes(bytes: &[u8]) -> String {
    let mut hasher = crate::storage::digest::Sha256::new();
    hasher.update(bytes);
    hasher.finish()
}

fn sha256_json_value(value: &Value) -> Result<String, SyncError> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| SyncError::message(e.to_string()))?;
    Ok(sha256_bytes(&bytes))
}

fn remove_file_if_present(path: &Path) -> std::io::Result<()> {
    for attempt in 0..4 {
        match std::fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied && attempt < 3 => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// Remove unreferenced `.{zip}.rollback-*.bak` backups left behind if a prior
/// process crashed during backup preparation before publishing a journal. Must
/// only be called under `.release.lock` after any active journal has been
/// reconciled and removed.
fn sweep_orphaned_rollback_backups(local_zip: &Path) {
    let dir = local_zip
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !is_rollback_backup_name(local_zip, name_str) {
            continue;
        }
        let path = entry.path();
        if std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file()) {
            let _ = remove_file_if_present(&path);
        }
    }
}

async fn hash_file_optional_async(path: PathBuf) -> std::io::Result<Option<String>> {
    tokio::task::spawn_blocking(move || hash_file_optional(&path))
        .await
        .map_err(|e| std::io::Error::other(format!("archive hash worker failed: {e}")))?
}

/// Reconcile a leftover publication journal from a previously interrupted or
/// failed release commit under `.release.lock` before trusting the cached
/// archive or metadata. Full-archive hashing is offloaded to Tokio's blocking
/// pool while all filesystem mutations stay on the lease-owning task.
async fn reconcile_pending_rollback_async(spec: &ReleaseSpec) -> Result<(), SyncError> {
    let journal_path = rollback_journal_path(&spec.local_zip);
    match std::fs::symlink_metadata(&journal_path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            sweep_orphaned_rollback_backups(&spec.local_zip);
            return Ok(());
        }
        Err(err) => return Err(SyncError::Io(err)),
        Ok(_) => {}
    }

    let raw = std::fs::read(&journal_path).map_err(|err| {
        SyncError::Message(format!(
            "{ROLLBACK_FAILED_PREFIX}: could not read pending rollback journal at {} ({err})",
            journal_path.display()
        ))
    })?;
    let journal: RollbackJournal = serde_json::from_slice(&raw).map_err(|err| {
        SyncError::Message(format!(
            "{ROLLBACK_FAILED_PREFIX}: invalid pending rollback journal at {} ({err})",
            journal_path.display()
        ))
    })?;

    let dir = spec
        .local_zip
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let backup_path = match journal.backup.as_deref() {
        Some(name) => {
            if !is_rollback_backup_name(&spec.local_zip, name) {
                return Err(SyncError::Message(format!(
                    "{ROLLBACK_FAILED_PREFIX}: invalid backup name in pending rollback journal at {}",
                    journal_path.display()
                )));
            }
            Some(dir.join(name))
        }
        None => None,
    };

    let current_meta_sha256 = hash_file_optional(&release_cache_path(spec)).map_err(|err| {
        SyncError::Message(format!(
            "{ROLLBACK_FAILED_PREFIX}: could not inspect release metadata during recovery ({err})"
        ))
    })?;
    let current_zip_sha256 = hash_file_optional_async(spec.local_zip.clone())
        .await
        .map_err(|err| {
            SyncError::Message(format!(
                "{ROLLBACK_FAILED_PREFIX}: could not inspect live archive during recovery ({err})"
            ))
        })?;

    // Case 1: Metadata matches `target_meta_sha256`. Verify the live archive
    // ALSO matches `target_zip_sha256` before discarding recovery evidence
    // (a crash before directory sync could leave target metadata with the old ZIP).
    if current_meta_sha256.as_deref() == Some(journal.target_meta_sha256.as_str()) {
        if current_zip_sha256.as_deref() != Some(journal.target_zip_sha256.as_str()) {
            return Err(SyncError::Message(format!(
                "{ROLLBACK_FAILED_PREFIX}: release metadata matches target generation but live archive at {} does not; retaining archive and journal",
                spec.local_zip.display()
            )));
        }
        if let Some(backup_path) = backup_path {
            remove_file_if_present(&backup_path).map_err(|err| {
                SyncError::Message(format!(
                    "{ROLLBACK_FAILED_PREFIX}: could not remove stale release backup at {} ({err})",
                    backup_path.display()
                ))
            })?;
        }
        remove_file_if_present(&journal_path).map_err(|err| {
            SyncError::Message(format!(
                "{ROLLBACK_FAILED_PREFIX}: could not remove stale release journal at {} ({err})",
                journal_path.display()
            ))
        })?;
        sweep_orphaned_rollback_backups(&spec.local_zip);
        return Ok(());
    }

    // Case 2: Metadata matches neither target nor previous.
    if current_meta_sha256 != journal.previous_meta_sha256 {
        // Missing metadata when previous metadata existed is indeterminate,
        // NOT proof of a newer shared-volume publication: fail closed.
        if current_meta_sha256.is_none() {
            return Err(SyncError::Message(format!(
                "{ROLLBACK_FAILED_PREFIX}: release metadata is missing while rollback journal is pending; retaining archive and journal"
            )));
        }
        // Another writer published a distinct `release_meta.json`: clean up
        // our obsolete backup and journal without touching `local_zip`.
        if let Some(backup_path) = backup_path {
            remove_file_if_present(&backup_path).map_err(|err| {
                SyncError::Message(format!(
                    "{ROLLBACK_FAILED_PREFIX}: could not remove stale release backup at {} ({err})",
                    backup_path.display()
                ))
            })?;
        }
        remove_file_if_present(&journal_path).map_err(|err| {
            SyncError::Message(format!(
                "{ROLLBACK_FAILED_PREFIX}: could not remove stale release journal at {} ({err})",
                journal_path.display()
            ))
        })?;
        sweep_orphaned_rollback_backups(&spec.local_zip);
        return Ok(());
    }

    if let Some(backup_path) = backup_path {
        let prev_zip_sha = journal.previous_zip_sha256.as_deref();
        match std::fs::symlink_metadata(&backup_path) {
            Ok(_) => {
                if same_file(&backup_path, &spec.local_zip) {
                    // Interruption happened before replacing `local_zip`: on
                    // POSIX, renaming one hard link over another is a no-op
                    // that leaves the redundant backup link behind.
                    remove_file_if_present(&backup_path).map_err(|err| {
                        SyncError::Message(format!(
                            "{ROLLBACK_FAILED_PREFIX}: could not remove redundant rollback hard link at {} ({err})",
                            backup_path.display()
                        ))
                    })?;
                } else if prev_zip_sha.is_some() && current_zip_sha256.as_deref() == prev_zip_sha {
                    // `local_zip` already holds the previous archive bytes
                    // (e.g. copy-fallback backup before replacement).
                    remove_file_if_present(&backup_path).map_err(|err| {
                        SyncError::Message(format!(
                            "{ROLLBACK_FAILED_PREFIX}: could not remove redundant rollback backup at {} ({err})",
                            backup_path.display()
                        ))
                    })?;
                } else if current_zip_sha256.is_none()
                    || current_zip_sha256.as_deref() == Some(journal.target_zip_sha256.as_str())
                {
                    // Verify the backup archive digest matches `previous_zip_sha256`
                    // before restoring it over `local_zip`.
                    let backup_sha256 = hash_file_optional_async(backup_path.clone())
                        .await
                        .map_err(|err| {
                            SyncError::Message(format!(
                                "{ROLLBACK_FAILED_PREFIX}: could not verify rollback backup at {} ({err})",
                                backup_path.display()
                            ))
                        })?;
                    if prev_zip_sha.is_none() || backup_sha256.as_deref() != prev_zip_sha {
                        return Err(SyncError::Message(format!(
                            "{ROLLBACK_FAILED_PREFIX}: rollback backup at {} failed digest verification; retaining archive and journal",
                            backup_path.display()
                        )));
                    }
                    std::fs::rename(&backup_path, &spec.local_zip).map_err(|err| {
                        SyncError::Message(format!(
                            "{ROLLBACK_FAILED_PREFIX}: pending rollback backup at {} could not be restored ({err})",
                            backup_path.display()
                        ))
                    })?;
                    let _ = sync_parent_dir_async(&spec.local_zip).await;
                } else {
                    // Live archive matches neither previous nor target digest
                    // while metadata still describes the previous generation:
                    // preserve the unrelated archive AND fail closed without
                    // discarding recovery evidence.
                    return Err(SyncError::Message(format!(
                        "{ROLLBACK_FAILED_PREFIX}: live archive at {} matches neither previous nor target generation; retaining archive and journal",
                        spec.local_zip.display()
                    )));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                // Idempotent recovery: if the backup was already moved back
                // onto `local_zip` right before a crash prior to deleting the
                // journal, `local_zip` already matches `previous_zip_sha256`.
                if !(prev_zip_sha.is_some() && current_zip_sha256.as_deref() == prev_zip_sha) {
                    return Err(SyncError::Message(format!(
                        "{ROLLBACK_FAILED_PREFIX}: pending rollback backup at {} is missing while live archive does not match previous generation",
                        backup_path.display()
                    )));
                }
            }
            Err(err) => {
                return Err(SyncError::Message(format!(
                    "{ROLLBACK_FAILED_PREFIX}: pending rollback backup at {} is unavailable ({err})",
                    backup_path.display()
                )));
            }
        }
    } else if current_zip_sha256.as_deref() == Some(journal.target_zip_sha256.as_str()) {
        // No previous archive existed and `local_zip` holds our uncommitted
        // target archive: remove it cleanly.
        remove_file_if_present(&spec.local_zip).map_err(|err| {
            SyncError::Message(format!(
                "{ROLLBACK_FAILED_PREFIX}: uncommitted archive at {} could not be removed ({err})",
                spec.local_zip.display()
            ))
        })?;
        let _ = sync_parent_dir_async(&spec.local_zip).await;
    } else if current_zip_sha256.is_some() {
        // No previous archive existed, metadata is still unchanged, yet an
        // unrelated archive is present at `local_zip`: preserve it and fail
        // closed rather than trusting the mismatched pair.
        return Err(SyncError::Message(format!(
            "{ROLLBACK_FAILED_PREFIX}: unexpected archive at {} does not match uncommitted target; retaining archive and journal",
            spec.local_zip.display()
        )));
    }

    remove_file_if_present(&journal_path).map_err(|err| {
        SyncError::Message(format!(
            "{ROLLBACK_FAILED_PREFIX}: could not remove reconciled rollback journal at {} ({err})",
            journal_path.display()
        ))
    })?;
    sweep_orphaned_rollback_backups(&spec.local_zip);
    Ok(())
}

/// Recognize hard-link errors that warrant a copy-based backup fallback:
/// cross-platform `Unsupported` / `PermissionDenied` (`EPERM`), plus Windows
/// `ERROR_INVALID_FUNCTION` (1) and `ERROR_NOT_SUPPORTED` (50) which Rust maps
/// to `Uncategorized` on some filesystems and network shares.
fn is_hard_link_fallback_error(err: &std::io::Error) -> bool {
    if matches!(
        err.kind(),
        std::io::ErrorKind::Unsupported | std::io::ErrorKind::PermissionDenied
    ) {
        return true;
    }
    #[cfg(windows)]
    if matches!(err.raw_os_error(), Some(1 | 50)) {
        return true;
    }
    false
}

/// Prepare a rollback backup of `local_zip` and compute its SHA-256 without
/// removing its live path or blocking Tokio worker threads on full-archive
/// copies or hashing. Rejects directory destinations before touching the
/// filesystem.
async fn prepare_zip_backup_async(
    local_zip: &Path,
) -> Result<Option<(TempFileGuard, String)>, SyncError> {
    let dir = local_zip
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    match std::fs::symlink_metadata(local_zip) {
        Ok(meta) if meta.is_dir() => {
            return Err(SyncError::Io(std::io::Error::new(
                std::io::ErrorKind::IsADirectory,
                format!(
                    "release destination is a directory: {}",
                    local_zip.display()
                ),
            )));
        }
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(SyncError::Io(err)),
    }

    let backup_path = dir.join(format!(
        "{}{}.bak",
        rollback_backup_prefix(local_zip),
        random_suffix()
    ));
    let backup_guard = TempFileGuard::new(backup_path.clone());
    match std::fs::hard_link(local_zip, backup_guard.path()) {
        Ok(()) => {
            let hash_path = backup_guard.path().to_path_buf();
            let sha256 = tokio::task::spawn_blocking(move || hash_file_io(&hash_path))
                .await
                .map_err(|e| SyncError::message(format!("zip backup hash worker failed: {e}")))??;
            Ok(Some((backup_guard, sha256)))
        }
        Err(err) if is_hard_link_fallback_error(&err) => {
            // Offload full-archive backup copy + incremental SHA-256 onto
            // Tokio's blocking pool with cancellation-safe ownership so slow
            // volumes never stall async request handling or lease heartbeats,
            // and dropping the future cleans up any partial `.bak` file cleanly.
            drop(backup_guard);
            enum CopyState {
                Pending,
                Ready(PathBuf),
                Cancelled,
            }
            struct CopyDropGuard {
                state: std::sync::Arc<std::sync::Mutex<CopyState>>,
                disarmed: bool,
            }
            impl Drop for CopyDropGuard {
                fn drop(&mut self) {
                    if self.disarmed {
                        return;
                    }
                    if let Ok(mut guard) = self.state.lock() {
                        let prev = std::mem::replace(&mut *guard, CopyState::Cancelled);
                        if let CopyState::Ready(path) = prev {
                            let _ = std::fs::remove_file(path);
                        }
                    }
                }
            }
            let state = std::sync::Arc::new(std::sync::Mutex::new(CopyState::Pending));
            let mut cancel_guard = CopyDropGuard {
                state: std::sync::Arc::clone(&state),
                disarmed: false,
            };
            let src = local_zip.to_path_buf();
            let dst = backup_path;
            let worker_state = std::sync::Arc::clone(&state);
            let (copied, sha256) = tokio::task::spawn_blocking(move || {
                let copy_result = (|| -> std::io::Result<String> {
                    use std::io::{Read as _, Write as _};
                    let mut src_file = std::fs::File::open(&src)?;
                    let mut dst_file = std::fs::File::create(&dst)?;
                    let mut hasher = crate::storage::digest::Sha256::new();
                    let mut buf = [0u8; 64 * 1024];
                    loop {
                        let n = src_file.read(&mut buf)?;
                        if n == 0 {
                            break;
                        }
                        dst_file.write_all(&buf[..n])?;
                        hasher.update(&buf[..n]);
                    }
                    dst_file.sync_all()?;
                    Ok(hasher.finish())
                })();
                let sha256 = match copy_result {
                    Ok(sha) => sha,
                    Err(err) => {
                        let _ = std::fs::remove_file(&dst);
                        return Err(SyncError::Io(err));
                    }
                };
                let mut s = worker_state.lock().expect("backup copy state lock");
                match *s {
                    CopyState::Cancelled => {
                        drop(s);
                        let _ = std::fs::remove_file(&dst);
                        Err(SyncError::message("zip backup copy cancelled"))
                    }
                    CopyState::Pending | CopyState::Ready(_) => {
                        *s = CopyState::Ready(dst.clone());
                        Ok((dst, sha256))
                    }
                }
            })
            .await
            .map_err(|e| SyncError::message(format!("zip backup worker failed: {e}")))??;
            cancel_guard.disarmed = true;
            Ok(Some((TempFileGuard::new(copied), sha256)))
        }
        Err(err) => Err(SyncError::Io(err)),
    }
}

/// Commit the newly downloaded ZIP and its already-staged metadata as a pair
/// with no intervening `.await` cancellation points or blocking directory syncs
/// on Tokio worker threads while preserving atomic visibility of `local_zip`
/// for concurrent readers. Assumes the rollback journal and backup are already
/// durably published on disk; leaves post-commit directory sync and cleanup to
/// the caller.
fn commit_release_pair_sync(
    tmp_zip: &mut TempFileGuard,
    local_zip: &Path,
    backup: &mut Option<TempFileGuard>,
    journal_guard: &mut TempFileGuard,
    staged_meta: StagedJsonFile,
) -> Result<(), SyncError> {
    let tmp_path = tmp_zip.path().to_path_buf();
    std::fs::rename(&tmp_path, local_zip)?;
    let _ = tmp_zip.disarm();

    if let Err(err) = staged_meta.commit() {
        if let Some(mut backup_guard) = backup.take() {
            let backup_path = backup_guard.path().to_path_buf();
            match std::fs::rename(&backup_path, local_zip) {
                Ok(()) => {
                    let _ = backup_guard.disarm();
                }
                Err(restore_err) => {
                    // Preserve both the backup and journal so subsequent syncs
                    // reconcile them under `.release.lock` before trusting the
                    // cache.
                    let _ = backup_guard.disarm();
                    let _ = journal_guard.disarm();
                    return Err(SyncError::Message(format!(
                        "{ROLLBACK_FAILED_PREFIX}: metadata commit failed ({err}); restoring previous archive failed ({restore_err}); backup preserved at {}",
                        backup_path.display()
                    )));
                }
            }
        } else if let Err(remove_err) = remove_file_if_present(local_zip) {
            let _ = journal_guard.disarm();
            return Err(SyncError::Message(format!(
                "{ROLLBACK_FAILED_PREFIX}: metadata commit failed ({err}); removing uncommitted archive failed ({remove_err})"
            )));
        }
        return Err(err);
    }

    Ok(())
}

/// `downloadReleaseAsset`: stream to a temp file (incremental sha256),
/// verify the factory manifest when enabled, validate entries, then atomically
/// replace the zip and persist release metadata. Failures keep the old zip.
/// `downloadReleaseAsset` — public for interop tests that need the exact
/// writer (zip + release_meta) the state machine uses.
pub async fn download_release_asset(
    transport: &dyn Transport,
    spec: &ReleaseSpec,
    tag: &str,
    asset_url: &str,
    timeout_ms: u64,
) -> Result<(), SyncError> {
    download_release_asset_with_meta_hook(transport, spec, tag, asset_url, timeout_ms, || {}).await
}

async fn download_release_asset_with_meta_hook<F>(
    transport: &dyn Transport,
    spec: &ReleaseSpec,
    tag: &str,
    asset_url: &str,
    timeout_ms: u64,
    after_meta_stage: F,
) -> Result<(), SyncError>
where
    F: FnOnce() + Send + 'static,
{
    let dir = spec
        .local_zip
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let mut tmp = TempFileGuard::new(dir.join(format!(
        ".{}.{}.tmp",
        zip_basename(&spec.local_zip),
        random_suffix()
    )));
    std::fs::create_dir_all(&dir)?;
    let stats = transport
        .download(asset_url, tmp.path(), timeout_ms)
        .await
        .map_err(|e| SyncError::Message(format!("{e} downloading {}", spec.asset_name)))?;
    let target_zip_sha256 = stats.sha256.clone();
    if spec.verify_manifest {
        verify_release_manifest(transport, spec, tag, stats, timeout_ms).await?;
    }
    let missing = crate::sync::validation::zip_missing_entries(tmp.path(), &spec.validator)?;
    if !missing.is_empty() {
        return Err(SyncError::Message(format!(
            "Downloaded {} is missing required entries: {}",
            spec.asset_name,
            missing.join(", ")
        )));
    }
    // Stage and fsync release metadata BEFORE replacing the live ZIP so
    // cancellation or sync_all failure leaves the existing ZIP/metadata
    // pair untouched and TempFileGuard removes the downloaded ZIP temp file.
    // Strip the namespace prefix: data-<vid> → <vid>, datarev-<vid>-rN → <vid>-rN.
    let meta_path = release_cache_path(spec);
    let previous_meta_sha256 = hash_file_optional(&meta_path)?;
    let mut meta = CacheMeta {
        repo: spec.repo_slug(),
        branch: "releases".to_string(),
        commit_sha: tag_suffix(tag),
        fetched_at: now_iso(),
        files: vec![spec.asset_name.clone()],
    };
    let mut meta_value = release_meta_value(&meta);
    let mut target_meta_sha256 = sha256_json_value(&meta_value)?;
    if previous_meta_sha256.as_deref() == Some(target_meta_sha256.as_str()) {
        // Ensure the target metadata bytes strictly differ from the pre-existing
        // metadata even on sub-millisecond same-tag re-downloads so rollback
        // reconciliation always distinguishes pre-commit from post-commit.
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        meta.fetched_at = now_iso();
        meta_value = release_meta_value(&meta);
        target_meta_sha256 = sha256_json_value(&meta_value)?;
    }
    let staged_meta = super::primitives::stage_atomic_write_json_async_with_hook(
        meta_path,
        meta_value,
        after_meta_stage,
    )
    .await?;
    let (mut backup, previous_zip_sha256) = match prepare_zip_backup_async(&spec.local_zip).await? {
        Some((guard, sha)) => (Some(guard), Some(sha)),
        None => (None, None),
    };
    let journal_path = rollback_journal_path(&spec.local_zip);
    let journal_value = serde_json::to_value(&RollbackJournal {
        backup: backup.as_ref().map(|guard| zip_basename(guard.path())),
        previous_zip_sha256,
        previous_meta_sha256,
        target_meta_sha256,
        target_zip_sha256,
    })
    .map_err(|e| SyncError::message(e.to_string()))?;
    let staged_journal =
        super::primitives::stage_atomic_write_json_async(journal_path.clone(), journal_value)
            .await?;

    // Publish the journal and flush the parent directory off Tokio's worker
    // threads BEFORE mutating `local_zip`. If cancelled here, `journal_guard`,
    // `backup`, and `tmp` all drop cleanly without touching `local_zip`.
    staged_journal.commit()?;
    let mut journal_guard = TempFileGuard::new(journal_path);
    sync_parent_dir_async(&spec.local_zip).await?;

    commit_release_pair_sync(
        &mut tmp,
        &spec.local_zip,
        &mut backup,
        &mut journal_guard,
        staged_meta,
    )?;

    // Both `local_zip` and `release_meta.json` are now committed. Disarm the
    // cleanup guards BEFORE awaiting the post-commit directory sync so future
    // cancellation cannot delete the backup/journal ahead of the durability
    // barrier; the next sync cleans them up once both committed digests match.
    let committed_backup = backup.take().map(|mut guard| guard.disarm());
    let committed_journal = journal_guard.disarm();
    if sync_parent_dir_async(&spec.local_zip).await.is_ok() {
        let backup_removed = match committed_backup {
            Some(ref path) => remove_file_if_present(path).is_ok(),
            None => true,
        };
        if backup_removed {
            let _ = remove_file_if_present(&committed_journal);
        }
    }
    Ok(())
}

async fn verify_release_manifest(
    transport: &dyn Transport,
    spec: &ReleaseSpec,
    tag: &str,
    stats: super::transport::DownloadStats,
    timeout_ms: u64,
) -> Result<(), SyncError> {
    let manifest_url = if tag == "unknown" {
        format!(
            "https://github.com/{}/{}/releases/latest/download/manifest.json",
            spec.owner, spec.repo
        )
    } else {
        format!(
            "https://github.com/{}/{}/releases/download/{tag}/manifest.json",
            spec.owner, spec.repo
        )
    };
    let response = match transport.fetch_json(&manifest_url, timeout_ms).await {
        Ok(value) => value,
        // A direct 404 is allowed only for legacy releases predating manifests.
        Err(TransportError::AssetNotFound(_)) if !tag.starts_with("datarev-") => return Ok(()),
        Err(TransportError::AssetNotFound(_)) => {
            return Err(SyncError::message("manifest unavailable: HTTP 404"))
        }
        Err(TransportError::Http(status)) => {
            return Err(SyncError::message(format!(
                "manifest unavailable: HTTP {status}"
            )))
        }
        Err(TransportError::InvalidJson(_)) => {
            return Err(SyncError::message("manifest is invalid JSON"))
        }
        Err(_) => return Err(SyncError::message("manifest unavailable: transfer failed")),
    };
    if !response.is_object() {
        return Err(SyncError::message("manifest root must be an object"));
    }
    if response.get("contractVersion").and_then(|v| v.as_str())
        != Some(super::types::DATA_CONTRACT_VERSION)
    {
        return Err(SyncError::message(
            "manifest has unsupported contractVersion",
        ));
    }
    if let Some(parsed) = super::discovery::parse_data_tag(tag) {
        if let Some(source) = response.get("source") {
            if source.get("versionId").and_then(|v| v.as_str()) != Some(parsed.version_id.as_str())
            {
                return Err(SyncError::message(
                    "manifest source version does not match release tag",
                ));
            }
        }
        if parsed.revision > 1 {
            // datarev releases must declare their revision; a missing field
            // means the manifest was not produced by the revision pipeline.
            if response.get("publicationRevision").and_then(|v| v.as_f64())
                != Some(parsed.revision as f64)
            {
                return Err(SyncError::Message(format!(
                    "manifest publicationRevision mismatch, expected {}",
                    parsed.revision
                )));
            }
        }
    }
    let expected = response.get("assets").and_then(|a| a.get(&spec.asset_name));
    let size = expected
        .and_then(|e| e.get("size"))
        .and_then(|v| v.as_f64());
    let sha = expected
        .and_then(|e| e.get("sha256"))
        .and_then(|v| v.as_str());
    let (Some(size), Some(sha)) = (size, sha) else {
        return Err(SyncError::message(format!(
            "manifest has no valid entry for {}",
            spec.asset_name
        )));
    };
    if size != stats.bytes as f64 || sha != stats.sha256 {
        return Err(SyncError::message(format!(
            "manifest mismatch for {}: size or SHA-256 differs",
            spec.asset_name
        )));
    }
    // The zip was hashed while streaming; no re-read is needed here.
    Ok(())
}

/// The decision tree, run under `.release.lock`:
/// 1. fresh cache + valid zip → up_to_date (skip the API call)
/// 2. network failure → offline_fallback / no_data (with the blind-download
///    and recorded-release protections)
/// 3. tag unchanged + zip valid → up_to_date (refresh fetchedAt)
/// 4. tag changed or zip missing → download → updated / fallback
async fn sync_release_locked(
    transport: &dyn Transport,
    spec: &ReleaseSpec,
    force_check: bool,
) -> Result<SyncResult, SyncError> {
    if let Err(err) = reconcile_pending_rollback_async(spec).await {
        return Ok(SyncResult::new(
            SyncStatus::NoData,
            None,
            Some(err.to_string()),
        ));
    }

    let cache = load_release_meta(spec);
    let zip_error = release_zip_error(spec);
    let zip_ok = zip_error.is_none();

    if !force_check {
        if let Some(cache) = &cache {
            if zip_ok && cache_is_fresh(cache) {
                return Ok(SyncResult::new(
                    SyncStatus::UpToDate,
                    Some(cache.commit_sha.clone()),
                    None,
                ));
            }
        }
    }

    let latest = check_latest_release(transport, spec, DISCOVERY_TIMEOUT_MS).await?;

    let Some((tag, url)) = latest else {
        if zip_ok {
            return Ok(SyncResult::new(
                SyncStatus::OfflineFallback,
                cache.as_ref().map(|c| c.commit_sha.clone()),
                Some("Network unavailable".to_string()),
            ));
        }
        // No zip and API unreachable — a recorded, parseable release cannot
        // be blindly replaced by "latest".
        if let Some(cache) = &cache {
            if parse_release_suffix(&cache.commit_sha).is_some() {
                return Ok(SyncResult::new(
                    SyncStatus::NoData,
                    Some(cache.commit_sha.clone()),
                    Some(
                        "Network unavailable; cannot verify replacement of recorded release"
                            .to_string(),
                    ),
                ));
            }
        }
        if !transport.mirrors().is_empty() {
            let blind_url = format!(
                "https://github.com/{}/{}/releases/latest/download/{}",
                spec.owner, spec.repo, spec.asset_name
            );
            return match download_release_asset(
                transport,
                spec,
                "unknown",
                &blind_url,
                DEFAULT_ASSET_TIMEOUT_MS,
            )
            .await
            {
                Ok(()) => Ok(SyncResult::new(
                    SyncStatus::Updated,
                    Some("unknown".to_string()),
                    None,
                )),
                Err(err) => Ok(SyncResult::new(
                    SyncStatus::NoData,
                    None,
                    Some(err.to_string()),
                )),
            };
        }
        let error = if let Some(error) = spec.local_zip.exists().then_some(zip_error).flatten() {
            format!("Network unavailable and no cached zip; cached zip invalid: {error}")
        } else {
            "Network unavailable and no cached zip".to_string()
        };
        return Ok(SyncResult::new(SyncStatus::NoData, None, Some(error)));
    };

    let commit_sha = tag_suffix(&tag);

    // A recorded release outranks a missing zip: refuse the downgrade of the
    // recorded generation while the cached zip is unavailable.
    if let Some(cache) = &cache {
        if !zip_ok {
            let local = parse_release_suffix(&cache.commit_sha);
            let upstream = parse_release_suffix(&commit_sha);
            if let (Some(local), Some(upstream)) = (local, upstream) {
                if local.version_id > upstream.version_id
                    || (local.version_id == upstream.version_id
                        && local.revision > upstream.revision)
                {
                    return Ok(SyncResult::new(
                        SyncStatus::NoData,
                        Some(cache.commit_sha.clone()),
                        Some(
                            "Refusing downgrade of recorded release while cached zip is unavailable"
                                .to_string(),
                        ),
                    ));
                }
            }
        }
    }

    if let Some(cache) = &cache {
        if zip_ok && release_up_to_date(&cache.commit_sha, &commit_sha) {
            save_release_meta(
                spec,
                &CacheMeta {
                    fetched_at: now_iso(),
                    ..cache.clone()
                },
            )
            .await?;
            // Report the *installed* sha: this branch also covers refused
            // downgrades, where upstream is older than installed.
            return Ok(SyncResult::new(
                SyncStatus::UpToDate,
                Some(cache.commit_sha.clone()),
                None,
            ));
        }
    }

    match download_release_asset(transport, spec, &tag, &url, DEFAULT_ASSET_TIMEOUT_MS).await {
        Ok(()) => Ok(SyncResult::new(SyncStatus::Updated, Some(commit_sha), None)),
        Err(err) => {
            let error = err.to_string();
            if error.starts_with(ROLLBACK_FAILED_PREFIX) {
                return Ok(SyncResult::new(SyncStatus::NoData, None, Some(error)));
            }
            Ok(if zip_ok {
                SyncResult::new(
                    SyncStatus::OfflineFallback,
                    cache.as_ref().map(|c| c.commit_sha.clone()),
                    Some(error),
                )
            } else {
                SyncResult::new(SyncStatus::NoData, None, Some(error))
            })
        }
    }
}

/// `syncRelease`: publish a release ZIP and its metadata as one serialized
/// operation under `.release.lock`.
pub async fn sync_release(
    transport: &dyn Transport,
    spec: &ReleaseSpec,
    force_check: bool,
) -> SyncResult {
    sync_release_guarded(transport, spec, force_check, None).await
}

/// Runtime entry for the plain story ZIP, with source checks under its lock.
pub async fn sync_release_with_source(
    transport: &dyn Transport,
    spec: &ReleaseSpec,
    force_check: bool,
    source: &crate::config::DataSource,
) -> SyncResult {
    let root = spec.local_zip.parent().unwrap_or_else(|| Path::new("."));
    if let Err(error) = super::source_guard::ensure_async(root, source).await {
        return SyncResult::new(SyncStatus::NoData, None, Some(error));
    }
    sync_release_guarded(transport, spec, force_check, Some(source)).await
}

async fn sync_release_guarded(
    transport: &dyn Transport,
    spec: &ReleaseSpec,
    force_check: bool,
    source: Option<&crate::config::DataSource>,
) -> SyncResult {
    let result = async {
        if let Some(dir) = spec.local_zip.parent() {
            std::fs::create_dir_all(dir)?;
        }
        with_archive_activation_lock(
            spec.local_zip.parent().unwrap_or_else(|| Path::new(".")),
            ".release.lock",
            LockTiming::default(),
            || async {
                if let Some(source) = source {
                    let root = spec.local_zip.parent().unwrap_or_else(|| Path::new("."));
                    if let Err(error) = super::source_guard::ensure_async(root, source).await {
                        return Ok(SyncResult::new(SyncStatus::NoData, None, Some(error)));
                    }
                }
                sync_release_locked(transport, spec, force_check).await
            },
        )
        .await
        .and_then(|inner| inner)
    }
    .await;
    match result {
        Ok(result) => result,
        Err(err) => {
            if rollback_journal_path(&spec.local_zip).exists() {
                return SyncResult::new(SyncStatus::NoData, None, Some(err.to_string()));
            }
            let cache = load_release_meta(spec);
            let status = if release_zip_error(spec).is_none() {
                SyncStatus::OfflineFallback
            } else {
                SyncStatus::NoData
            };
            SyncResult::new(status, cache.map(|c| c.commit_sha), Some(err.to_string()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::write_zip_entries;
    use crate::sync::transport::{DownloadStats, TransportError};
    use crate::sync::types::ZipValidator;
    use async_trait::async_trait;
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::time::Duration;

    /// Scriptable transport: a queue of (url substring → outcome).
    struct FakeTransport {
        steps: Mutex<VecDeque<Step>>,
        mirrors: Vec<String>,
    }

    enum Step {
        Json(String, Result<Value, TransportError>),
        Download(String, Result<Vec<u8>, TransportError>),
    }

    impl FakeTransport {
        fn new(mirrors: Vec<String>) -> Self {
            Self {
                steps: Mutex::new(VecDeque::new()),
                mirrors,
            }
        }

        fn push_json(&self, url: &str, result: Result<Value, TransportError>) {
            self.steps
                .lock()
                .unwrap()
                .push_back(Step::Json(url.to_string(), result));
        }

        fn push_download(&self, url: &str, bytes: Result<Vec<u8>, TransportError>) {
            self.steps
                .lock()
                .unwrap()
                .push_back(Step::Download(url.to_string(), bytes));
        }

        fn remaining(&self) -> usize {
            self.steps.lock().unwrap().len()
        }
    }

    #[async_trait]
    impl Transport for FakeTransport {
        async fn download_file_limited(
            &self,
            url: &str,
            dest: &Path,
            timeout_ms: u64,
            limit: u64,
        ) -> Result<u64, TransportError> {
            let _ = (url, dest, timeout_ms, limit);
            Err(TransportError::Network(
                "bounded transfer unsupported by fixture".into(),
            ))
        }

        async fn fetch_json(&self, url: &str, _timeout_ms: u64) -> Result<Value, TransportError> {
            let step = self
                .steps
                .lock()
                .unwrap()
                .pop_front()
                .expect("scripted step for fetch_json");
            match step {
                Step::Json(want, result) => {
                    assert!(
                        url.contains(&want),
                        "fetch_json url {url} does not contain {want}"
                    );
                    result
                }
                Step::Download(..) => panic!("download step scripted for fetch_json"),
            }
        }

        async fn download(
            &self,
            url: &str,
            dest: &Path,
            _timeout_ms: u64,
        ) -> Result<DownloadStats, TransportError> {
            let step = self
                .steps
                .lock()
                .unwrap()
                .pop_front()
                .expect("scripted step for download");
            match step {
                Step::Download(want, result) => {
                    assert!(
                        url.contains(&want),
                        "download url {url} does not contain {want}"
                    );
                    let bytes = result?;
                    std::fs::write(dest, &bytes).unwrap();
                    use sha2::Digest;
                    Ok(DownloadStats {
                        bytes: bytes.len() as u64,
                        sha256: format!("{:x}", sha2::Sha256::digest(&bytes)),
                    })
                }
                Step::Json(..) => panic!("json step scripted for download"),
            }
        }

        fn mirrors(&self) -> Vec<String> {
            self.mirrors.clone()
        }
    }

    fn temp_spec(name: &str) -> (PathBuf, ReleaseSpec) {
        let (dir, mut spec) = temp_spec_with_validator(name, ZipValidator::StoryJson);
        spec.verify_manifest = false;
        (dir, spec)
    }

    /// TS sync.test.ts `tempSpec()` is a bare spec (no validateZip): the
    /// manifest tests mirror it, so a garbage cached zip still counts as
    /// "ok" for fallback status purposes.
    fn temp_spec_bare(name: &str) -> (PathBuf, ReleaseSpec) {
        temp_spec_with_validator(name, ZipValidator::None)
    }

    fn temp_spec_with_validator(name: &str, validator: ZipValidator) -> (PathBuf, ReleaseSpec) {
        let dir = std::env::temp_dir().join(format!("prts-rel-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let spec = ReleaseSpec {
            owner: "3aKHP".into(),
            repo: "arknights-data-pipeline".into(),
            asset_name: "zh_CN.zip".into(),
            local_zip: dir.join("storyjson/zh_CN.zip"),
            verify_manifest: false,
            validator,
        };
        (dir, spec)
    }

    fn write_story_zip(spec: &ReleaseSpec) {
        write_zip_entries(
            &spec.local_zip,
            &[
                ("zh_CN/gamedata/excel/story_review_table.json", b"{}"),
                ("zh_CN/storyinfo.json", b"{}"),
            ],
        )
        .unwrap();
    }

    fn write_meta(spec: &ReleaseSpec, sha: &str, fetched: &str) {
        std::fs::create_dir_all(spec.local_zip.parent().unwrap()).unwrap();
        std::fs::write(
            spec.local_zip.parent().unwrap().join("release_meta.json"),
            serde_json::to_string_pretty(&json!({
                "repo": "3aKHP/arknights-data-pipeline",
                "branch": "releases",
                "commit_sha": sha,
                "fetched_at": fetched,
                "files": ["zh_CN.zip"],
            }))
            .unwrap(),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn fresh_cache_with_valid_zip_skips_the_network() {
        let (_dir, spec) = temp_spec("fresh");
        write_story_zip(&spec);
        write_meta(&spec, "same-sha", "2099-01-01T00:00:00.000Z");
        let transport = FakeTransport::new(vec![]);
        let result = sync_release(&transport, &spec, false).await;
        assert_eq!(result.status, SyncStatus::UpToDate);
        assert_eq!(result.commit_sha.as_deref(), Some("same-sha"));
        assert_eq!(transport.remaining(), 0);
    }

    #[tokio::test]
    async fn forced_check_refreshes_fetched_at_when_tag_unchanged() {
        let (_dir, spec) = temp_spec("forced");
        write_story_zip(&spec);
        write_meta(
            &spec,
            "26-10-01-11-22-33_aabbcc",
            "2000-01-01T00:00:00.000Z",
        );
        let transport = FakeTransport::new(vec![]);
        transport.push_json(
            "releases?per_page=100",
            Ok(json!([{
                "tag_name": "data-26-10-01-11-22-33_aabbcc",
                "created_at": "2026-10-01T00:00:00Z",
                "assets": [{"name": "zh_CN.zip", "browser_download_url": "https://github.com/asset"}],
            }])),
        );
        let result = sync_release(&transport, &spec, true).await;
        assert_eq!(result.status, SyncStatus::UpToDate);
        assert_eq!(
            result.commit_sha.as_deref(),
            Some("26-10-01-11-22-33_aabbcc")
        );
        let meta =
            std::fs::read_to_string(spec.local_zip.parent().unwrap().join("release_meta.json"))
                .unwrap();
        assert!(meta.contains("26-10-01-11-22-33_aabbcc"));
        assert!(!meta.contains("2000-01-01"));
    }

    #[tokio::test]
    async fn network_failure_with_zip_is_offline_fallback() {
        let (_dir, spec) = temp_spec("offline");
        write_story_zip(&spec);
        let transport = FakeTransport::new(vec![]);
        transport.push_json(
            "releases?per_page=100",
            Err(TransportError::Network("network down".into())),
        );
        let result = sync_release(&transport, &spec, false).await;
        assert_eq!(result.status, SyncStatus::OfflineFallback);
        assert_eq!(result.commit_sha, None);
        assert_eq!(result.error.as_deref(), Some("Network unavailable"));
    }

    #[tokio::test]
    async fn network_failure_without_zip_is_no_data() {
        let (_dir, spec) = temp_spec("nodata");
        let transport = FakeTransport::new(vec![]);
        transport.push_json(
            "releases?per_page=100",
            Err(TransportError::Network("network down".into())),
        );
        let result = sync_release(&transport, &spec, false).await;
        assert_eq!(result.status, SyncStatus::NoData);
        assert_eq!(
            result.error.as_deref(),
            Some("Network unavailable and no cached zip")
        );
    }

    #[tokio::test]
    async fn invalid_cached_zip_converts_offline_to_no_data() {
        let (_dir, spec) = temp_spec("invalid-zip");
        std::fs::create_dir_all(spec.local_zip.parent().unwrap()).unwrap();
        std::fs::write(&spec.local_zip, "cached").unwrap();
        let transport = FakeTransport::new(vec![]);
        transport.push_json(
            "releases?per_page=100",
            Err(TransportError::Network("network down".into())),
        );
        let result = sync_release(&transport, &spec, false).await;
        assert_eq!(result.status, SyncStatus::NoData);
        assert!(result
            .error
            .as_deref()
            .unwrap()
            .starts_with("Network unavailable and no cached zip; cached zip invalid:"));
    }

    #[tokio::test]
    async fn fresh_cache_does_not_mask_invalid_zip() {
        let (_dir, spec) = temp_spec("fresh-invalid");
        std::fs::create_dir_all(spec.local_zip.parent().unwrap()).unwrap();
        std::fs::write(&spec.local_zip, "cached").unwrap();
        write_meta(&spec, "cached-sha", &now_iso());
        let transport = FakeTransport::new(vec![]);
        transport.push_json(
            "releases?per_page=100",
            Err(TransportError::Network("network down".into())),
        );
        let result = sync_release(&transport, &spec, false).await;
        assert_eq!(result.status, SyncStatus::NoData);
        assert_eq!(transport.remaining(), 0); // the API WAS consulted
    }

    #[tokio::test]
    async fn invalid_meta_fields_reject_the_cache() {
        let (_dir, spec) = temp_spec("bad-meta");
        write_story_zip(&spec);
        for fields in [
            json!({"repo": "3aKHP/arknights-data-pipeline", "branch": "releases", "commit_sha": "", "fetched_at": "2099-01-01T00:00:00.000Z", "files": ["zh_CN.zip"]}),
            json!({"repo": "3aKHP/arknights-data-pipeline", "branch": "releases", "commit_sha": "sha", "fetched_at": "", "files": ["zh_CN.zip"]}),
        ] {
            std::fs::write(
                spec.local_zip.parent().unwrap().join("release_meta.json"),
                serde_json::to_string(&fields).unwrap(),
            )
            .unwrap();
            let transport = FakeTransport::new(vec![]);
            transport.push_json(
                "releases?per_page=100",
                Err(TransportError::Network("network down".into())),
            );
            let result = sync_release(&transport, &spec, false).await;
            assert_eq!(result.status, SyncStatus::OfflineFallback, "{fields}");
            assert_eq!(result.commit_sha, None);
        }
    }

    #[tokio::test]
    async fn python_written_snake_case_meta_is_readable_and_fresh() {
        let (_dir, spec) = temp_spec("python-meta");
        write_story_zip(&spec);
        write_meta(&spec, "same-sha", "2099-01-01T00:00:00.000Z");
        let transport = FakeTransport::new(vec![]);
        let result = sync_release(&transport, &spec, false).await;
        assert_eq!(result.status, SyncStatus::UpToDate);
        assert_eq!(result.commit_sha.as_deref(), Some("same-sha"));
        // camelCase historical fields are accepted too.
        std::fs::write(
            spec.local_zip.parent().unwrap().join("release_meta.json"),
            serde_json::to_string(&json!({
                "repo": "3aKHP/arknights-data-pipeline",
                "branch": "releases",
                "commitSha": "camel-sha",
                "fetchedAt": "2099-01-01T00:00:00.000Z",
                "files": ["zh_CN.zip"],
            }))
            .unwrap(),
        )
        .unwrap();
        let result = sync_release(&transport, &spec, false).await;
        assert_eq!(result.status, SyncStatus::UpToDate);
        assert_eq!(result.commit_sha.as_deref(), Some("camel-sha"));
    }

    const VID: &str = "26-09-03-04-06-00_ed95a2";
    const VID_HYPHEN: &str = "26-10-08-04-51-28-56071834";

    #[tokio::test]
    async fn datarev_revision_downloads_and_stores_suffix() {
        let (_dir, spec) = temp_spec("datarev");
        write_story_zip(&spec);
        write_meta(&spec, VID, "2000-01-01T00:00:00.000Z");
        let transport = FakeTransport::new(vec![]);
        transport.push_json(
            "releases?per_page=100",
            Ok(json!([
                {"tag_name": format!("data-{VID}"), "created_at": "2026-09-05T00:00:00Z",
                 "assets": [{"name": "zh_CN.zip", "browser_download_url": "https://github.com/asset"}]},
                {"tag_name": format!("datarev-{VID}-r2"), "created_at": "2026-09-04T00:00:00Z",
                 "assets": [{"name": "zh_CN.zip", "browser_download_url": "https://github.com/asset"}]},
            ])),
        );
        let content = story_zip_bytes();
        transport.push_download("github.com/asset", Ok(content.clone()));
        let result = sync_release(&transport, &spec, true).await;
        assert_eq!(result.status, SyncStatus::Updated);
        assert_eq!(
            result.commit_sha.as_deref(),
            Some(format!("{VID}-r2").as_str())
        );
        assert_eq!(std::fs::read(&spec.local_zip).unwrap(), content);
        let meta =
            std::fs::read_to_string(spec.local_zip.parent().unwrap().join("release_meta.json"))
                .unwrap();
        assert!(meta.contains(&format!("\"commit_sha\": \"{VID}-r2\"")));
    }

    #[tokio::test]
    async fn installed_revision_stays_up_to_date() {
        for vid in [VID, VID_HYPHEN] {
            let (_dir, spec) = temp_spec(&format!("uptodate-{vid}"));
            write_story_zip(&spec);
            write_meta(&spec, &format!("{vid}-r2"), "2000-01-01T00:00:00.000Z");
            let transport = FakeTransport::new(vec![]);
            transport.push_json(
                "releases?per_page=100",
                Ok(json!([
                    {"tag_name": format!("data-{vid}"),
                     "assets": [{"name": "zh_CN.zip", "browser_download_url": "https://github.com/asset"}]},
                    {"tag_name": format!("datarev-{vid}-r2"),
                     "assets": [{"name": "zh_CN.zip", "browser_download_url": "https://github.com/asset"}]},
                ])),
            );
            let before = std::fs::read(&spec.local_zip).unwrap();
            let result = sync_release(&transport, &spec, true).await;
            assert_eq!(result.status, SyncStatus::UpToDate, "{vid}");
            assert_eq!(
                result.commit_sha.as_deref(),
                Some(format!("{vid}-r2").as_str())
            );
            assert_eq!(transport.remaining(), 0);
            assert_eq!(std::fs::read(&spec.local_zip).unwrap(), before);
        }
    }

    fn story_zip_bytes() -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut cursor = std::io::Cursor::new(&mut bytes);
            let mut zip = zip::ZipWriter::new(&mut cursor);
            let options: zip::write::SimpleFileOptions = zip::write::FileOptions::default();
            use std::io::Write as _;
            zip.start_file("zh_CN/gamedata/excel/story_review_table.json", options)
                .unwrap();
            zip.write_all(b"{}").unwrap();
            zip.start_file("zh_CN/storyinfo.json", options).unwrap();
            zip.write_all(b"{}").unwrap();
            zip.finish().unwrap();
        }
        bytes
    }

    #[tokio::test]
    async fn refuses_downgrade_to_older_release() {
        for vid in [VID, VID_HYPHEN] {
            let (_dir, spec) = temp_spec(&format!("downgrade-{vid}"));
            write_story_zip(&spec);
            write_meta(&spec, &format!("{vid}-r2"), "2000-01-01T00:00:00.000Z");
            let transport = FakeTransport::new(vec![]);
            transport.push_json(
                "releases?per_page=100",
                Ok(json!([
                    {"tag_name": format!("data-{vid}"),
                     "assets": [{"name": "zh_CN.zip", "browser_download_url": "https://github.com/asset"}]},
                ])),
            );
            let result = sync_release(&transport, &spec, true).await;
            assert_eq!(result.status, SyncStatus::UpToDate, "{vid}");
            assert_eq!(
                result.commit_sha.as_deref(),
                Some(format!("{vid}-r2").as_str())
            );
            assert_eq!(transport.remaining(), 0);
        }
    }

    #[tokio::test]
    async fn recorded_revision_blocks_replacement_without_zip() {
        for vid in [VID, VID_HYPHEN] {
            for upstream in [None, Some(format!("data-{vid}"))] {
                let (_dir, spec) = temp_spec(&format!("recblock-{}-{}", vid, upstream.is_some()));
                // No zip on disk; meta records vid-r2.
                std::fs::create_dir_all(spec.local_zip.parent().unwrap()).unwrap();
                write_meta(&spec, &format!("{vid}-r2"), "2000-01-01T00:00:00.000Z");
                let transport = FakeTransport::new(vec!["https://mirror.test".into()]);
                match &upstream {
                    None => transport.push_json(
                        "releases?per_page=100",
                        Err(TransportError::Network("offline".into())),
                    ),
                    Some(tag) => transport.push_json(
                        "releases?per_page=100",
                        Ok(json!([
                            {"tag_name": tag,
                             "assets": [{"name": "zh_CN.zip", "browser_download_url": "https://github.com/asset"}]},
                        ])),
                    ),
                }
                let result = sync_release(&transport, &spec, true).await;
                assert_eq!(result.status, SyncStatus::NoData, "{vid} {upstream:?}");
                assert_eq!(
                    result.commit_sha.as_deref(),
                    Some(format!("{vid}-r2").as_str())
                );
                assert_eq!(transport.remaining(), 0, "no blind downloads");
            }
        }
    }

    #[tokio::test]
    async fn newer_revision_replaces_missing_zip() {
        let (_dir, spec) = temp_spec("recnewer");
        std::fs::create_dir_all(spec.local_zip.parent().unwrap()).unwrap();
        write_meta(&spec, &format!("{VID}-r2"), "2000-01-01T00:00:00.000Z");
        let transport = FakeTransport::new(vec![]);
        transport.push_json(
            "releases?per_page=100",
            Ok(json!([
                {"tag_name": format!("datarev-{VID}-r3"),
                 "assets": [{"name": "zh_CN.zip", "browser_download_url": "https://github.com/asset"}]},
            ])),
        );
        transport.push_download("github.com/asset", Ok(story_zip_bytes()));
        let result = sync_release(&transport, &spec, true).await;
        assert_eq!(result.status, SyncStatus::Updated);
        assert_eq!(
            result.commit_sha.as_deref(),
            Some(format!("{VID}-r3").as_str())
        );
    }

    #[tokio::test]
    async fn underscore_install_updates_from_hyphen_source() {
        let (_dir, spec) = temp_spec("cross-shape");
        write_story_zip(&spec);
        write_meta(&spec, &format!("{VID}-r2"), "2000-01-01T00:00:00.000Z");
        let transport = FakeTransport::new(vec![]);
        transport.push_json(
            "releases?per_page=100",
            Ok(json!([
                {"tag_name": format!("data-{VID_HYPHEN}"),
                 "assets": [{"name": "zh_CN.zip", "browser_download_url": "https://github.com/asset"}]},
            ])),
        );
        transport.push_download("github.com/asset", Ok(story_zip_bytes()));
        let result = sync_release(&transport, &spec, true).await;
        assert_eq!(result.status, SyncStatus::Updated);
        assert_eq!(result.commit_sha.as_deref(), Some(VID_HYPHEN));
    }

    #[tokio::test]
    async fn duplicate_release_identity_fails_closed_without_blind_download() {
        let (_dir, spec) = temp_spec("duplicate");
        let transport = FakeTransport::new(vec!["https://mirror.test".into()]);
        transport.push_json(
            "releases?per_page=100",
            Ok(json!([
                {"tag_name": format!("data-{VID}"), "assets": []},
                {"tag_name": format!("datarev-{VID}-r1"), "assets": []},
            ])),
        );
        let result = sync_release(&transport, &spec, true).await;
        assert_eq!(result.status, SyncStatus::NoData);
        assert!(result.error.as_deref().unwrap().contains("duplicate"));
        assert_eq!(transport.remaining(), 0);
    }

    #[tokio::test]
    async fn rejected_asset_url_fails_closed_without_blind_download_and_preserves_cache() {
        let tag = format!("datarev-{VID}-r2");
        let release_payload = json!([
            {
                "tag_name": tag,
                "assets": [
                    {"name": "zh_CN.zip", "browser_download_url": "https://evil.example/zh_CN.zip"}
                ]
            }
        ]);

        // Empty cache + configured mirror: must fail closed (NoData), never enter blind latest.
        let (_dir, spec) = temp_spec("rejected-empty");
        let spec = spec_verify(&spec, true);
        let transport = FakeTransport::new(vec!["https://mirror.test".into()]);
        transport.push_json("releases?per_page=100", Ok(release_payload.clone()));
        let result = sync_release(&transport, &spec, true).await;
        assert_eq!(result.status, SyncStatus::NoData);
        assert!(
            result
                .error
                .as_deref()
                .unwrap_or("")
                .contains("untrusted asset URL"),
            "unexpected error: {:?}",
            result.error
        );
        assert_eq!(transport.remaining(), 0);
        assert!(!spec.local_zip.exists());

        // Existing valid cache + configured mirror: must retain OfflineFallback and cached zip.
        let (_dir2, cached_spec) = temp_spec("rejected-cached");
        let cached_spec = spec_verify(&cached_spec, true);
        write_story_zip(&cached_spec);
        let transport2 = FakeTransport::new(vec!["https://mirror.test".into()]);
        transport2.push_json("releases?per_page=100", Ok(release_payload));
        let cached_result = sync_release(&transport2, &cached_spec, true).await;
        assert_eq!(cached_result.status, SyncStatus::OfflineFallback);
        assert!(
            cached_result
                .error
                .as_deref()
                .unwrap_or("")
                .contains("untrusted asset URL"),
            "unexpected error: {:?}",
            cached_result.error
        );
        assert_eq!(transport2.remaining(), 0);
        assert!(cached_spec.local_zip.is_file());
    }

    #[tokio::test]
    async fn missing_datarev_asset_fails_closed_without_blind_download_and_preserves_cache() {
        let tag = format!("datarev-{VID}-r2");
        let release_payload = json!([
            {
                "tag_name": tag,
                "assets": []
            }
        ]);

        let (_dir, spec) = temp_spec("missing-datarev-empty");
        let spec = spec_verify(&spec, true);
        let transport = FakeTransport::new(vec!["https://mirror.test".into()]);
        transport.push_json("releases?per_page=100", Ok(release_payload.clone()));
        let result = sync_release(&transport, &spec, true).await;
        assert_eq!(result.status, SyncStatus::NoData);
        assert!(
            result
                .error
                .as_deref()
                .unwrap_or("")
                .contains("missing asset"),
            "unexpected error: {:?}",
            result.error
        );
        assert_eq!(transport.remaining(), 0);
        assert!(!spec.local_zip.exists());

        let (_dir2, cached_spec) = temp_spec("missing-datarev-cached");
        let cached_spec = spec_verify(&cached_spec, true);
        write_story_zip(&cached_spec);
        let transport2 = FakeTransport::new(vec!["https://mirror.test".into()]);
        transport2.push_json("releases?per_page=100", Ok(release_payload));
        let cached_result = sync_release(&transport2, &cached_spec, true).await;
        assert_eq!(cached_result.status, SyncStatus::OfflineFallback);
        assert!(
            cached_result
                .error
                .as_deref()
                .unwrap_or("")
                .contains("missing asset"),
            "unexpected error: {:?}",
            cached_result.error
        );
        assert_eq!(transport2.remaining(), 0);
        assert!(cached_spec.local_zip.is_file());
    }

    #[tokio::test]
    async fn discovery_failure_errors_do_not_echo_control_characters_from_release_tags() {
        let injected_tag = format!("datarev-{VID}\r\nforged-log-line-r2");
        for (name, assets) in [
            (
                "rejected-url",
                json!([{"name": "zh_CN.zip", "browser_download_url": "https://evil.example/z.zip"}]),
            ),
            ("missing-asset", json!([])),
        ] {
            let (_dir, spec) = temp_spec(&format!("ctrl-{name}"));
            let spec = spec_verify(&spec, true);
            let transport = FakeTransport::new(vec!["https://mirror.test".into()]);
            transport.push_json(
                "releases?per_page=100",
                Ok(json!([{"tag_name": injected_tag, "assets": assets}])),
            );
            let result = sync_release(&transport, &spec, true).await;
            assert_eq!(result.status, SyncStatus::NoData, "{name}");
            let error = result.error.as_deref().unwrap_or("");
            assert!(!error.contains("forged-log-line"), "{name}: {error}");
            assert!(
                !error.chars().any(char::is_control),
                "{name}: control char leaked in {error:?}"
            );
            assert_eq!(transport.remaining(), 0, "{name}");
        }
    }

    #[tokio::test]
    async fn blind_download_via_mirrors_when_api_unreachable() {
        let (_dir, spec) = temp_spec("blind");
        let transport = FakeTransport::new(vec!["https://mirror.test".into()]);
        transport.push_json(
            "releases?per_page=100",
            Err(TransportError::Network("offline".into())),
        );
        transport.push_download("releases/latest/download/zh_CN.zip", Ok(story_zip_bytes()));
        let result = sync_release(&transport, &spec, true).await;
        assert_eq!(result.status, SyncStatus::Updated);
        assert_eq!(result.commit_sha.as_deref(), Some("unknown"));
        assert!(spec.local_zip.is_file());
    }

    #[tokio::test]
    async fn concurrent_release_checks_serialize_on_the_lock() {
        let (_dir, spec) = temp_spec("serialized");
        write_story_zip(&spec);

        // A transport whose fetch_json sleeps: two racing sync_release calls
        // would overlap without the .release.lock serializing them.
        struct SlowTransport {
            active: std::sync::atomic::AtomicUsize,
            max_active: std::sync::atomic::AtomicUsize,
        }
        #[async_trait]
        impl Transport for SlowTransport {
            async fn download_file_limited(
                &self,
                url: &str,
                dest: &Path,
                timeout_ms: u64,
                limit: u64,
            ) -> Result<u64, TransportError> {
                let _ = (url, dest, timeout_ms, limit);
                Err(TransportError::Network(
                    "bounded transfer unsupported by fixture".into(),
                ))
            }

            async fn fetch_json(&self, _url: &str, _t: u64) -> Result<Value, TransportError> {
                let active = self
                    .active
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                    + 1;
                self.max_active
                    .fetch_max(active, std::sync::atomic::Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(25)).await;
                self.active
                    .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                Err(TransportError::Network("network down".into()))
            }
            async fn download(
                &self,
                _u: &str,
                _d: &Path,
                _t: u64,
            ) -> Result<DownloadStats, TransportError> {
                Err(TransportError::Network("unused".into()))
            }
            fn mirrors(&self) -> Vec<String> {
                vec![]
            }
        }
        let transport = SlowTransport {
            active: std::sync::atomic::AtomicUsize::new(0),
            max_active: std::sync::atomic::AtomicUsize::new(0),
        };
        let spec = std::sync::Arc::new(spec);
        let (ra, rb) = tokio::join!(
            sync_release(&transport, &spec, true),
            sync_release(&transport, &spec, true),
        );
        assert_eq!(ra.status, SyncStatus::OfflineFallback);
        assert_eq!(rb.status, SyncStatus::OfflineFallback);
        assert_eq!(
            transport
                .max_active
                .load(std::sync::atomic::Ordering::SeqCst),
            1,
            "release checks must be serialized"
        );
        assert!(!spec
            .local_zip
            .parent()
            .unwrap()
            .join(".release.lock")
            .exists());
    }

    #[tokio::test]
    async fn manifest_verification_paths() {
        // The download must survive story-zip entry validation before the
        // manifest is even consulted, so serve a valid pack.
        let content = story_zip_bytes();
        use sha2::Digest;
        let sha = format!("{:x}", sha2::Sha256::digest(&content));

        struct Case {
            name: &'static str,
            manifest: Value,
            expect: &'static str,
            zip_kept: bool,
        }
        let cases = vec![
            Case {
                name: "revision mismatch fails closed",
                manifest: json!({
                    "contractVersion": "prts-mcp-data/v1",
                    "source": {"versionId": VID},
                    "publicationRevision": 3,
                    "assets": {"zh_CN.zip": {"size": content.len(), "sha256": sha}},
                }),
                expect: "offline_fallback",
                zip_kept: true,
            },
            Case {
                name: "missing revision fails closed",
                manifest: json!({
                    "contractVersion": "prts-mcp-data/v1",
                    "source": {"versionId": VID},
                    "assets": {"zh_CN.zip": {"size": content.len(), "sha256": sha}},
                }),
                expect: "offline_fallback",
                zip_kept: true,
            },
            Case {
                name: "matching revision updates",
                manifest: json!({
                    "contractVersion": "prts-mcp-data/v1",
                    "source": {"versionId": VID},
                    "publicationRevision": 2,
                    "assets": {"zh_CN.zip": {"size": content.len(), "sha256": sha}},
                }),
                expect: "updated",
                zip_kept: false,
            },
        ];
        for case in cases {
            let (_dir, spec) =
                temp_spec_bare(&format!("manifest-{}", case.name.contains("updates")));
            let spec = spec_verify(&spec, true);
            std::fs::create_dir_all(spec.local_zip.parent().unwrap()).unwrap();
            std::fs::write(&spec.local_zip, "old").unwrap();
            let transport = FakeTransport::new(vec![]);
            transport.push_json(
                "releases?per_page=100",
                Ok(json!([
                    {"tag_name": format!("datarev-{VID}-r2"),
                     "assets": [{"name": "zh_CN.zip", "browser_download_url": "https://github.com/asset"}]},
                ])),
            );
            transport.push_download("github.com/asset", Ok(content.clone()));
            transport.push_json("manifest.json", Ok(case.manifest.clone()));
            let result = sync_release(&transport, &spec, true).await;
            assert_eq!(result.status.as_str(), case.expect, "{}", case.name);
            let zip = std::fs::read_to_string(&spec.local_zip).unwrap_or_default();
            if case.zip_kept {
                assert_eq!(zip, "old", "{}", case.name);
            } else {
                assert_ne!(zip, "old", "{}", case.name);
            }
        }
    }

    fn spec_verify(spec: &ReleaseSpec, verify: bool) -> ReleaseSpec {
        let mut spec = spec.clone();
        spec.verify_manifest = verify;
        spec
    }

    #[tokio::test]
    async fn manifest_404_on_data_release_is_legacy_skip_but_datarev_fails() {
        for (tag, expect) in [
            (format!("data-{VID}"), "updated"), // legacy release: skip
            (format!("datarev-{VID}-r2"), "offline_fallback"), // datarev: fail
        ] {
            let (_dir, spec) = temp_spec("manifest404");
            let spec = spec_verify(&spec, true);
            write_story_zip(&spec);
            let transport = FakeTransport::new(vec![]);
            transport.push_json(
                "releases?per_page=100",
                Ok(json!([
                    {"tag_name": tag,
                     "assets": [{"name": "zh_CN.zip", "browser_download_url": "https://github.com/asset"}]},
                ])),
            );
            transport.push_download("github.com/asset", Ok(story_zip_bytes()));
            transport.push_json(
                "manifest.json",
                Err(TransportError::AssetNotFound(
                    "https://github.com/.../manifest.json".into(),
                )),
            );
            let result = sync_release(&transport, &spec, true).await;
            assert_eq!(result.status.as_str(), expect, "{tag}");
        }
    }

    #[tokio::test]
    async fn manifest_errors_redact_release_and_response_values() {
        let (_, spec) = temp_spec_bare("manifest-redaction");
        let injected = "secret\r\nforged";
        let tag = format!("datarev-{injected}-r2");
        let url = format!("https://github.com/{tag}/manifest.json");
        let contract = crate::sync::types::DATA_CONTRACT_VERSION;
        for (response, expected) in [
            (Err(TransportError::AssetNotFound(url.clone())), "HTTP 404"),
            (Err(TransportError::Network(url)), "transfer failed"),
            (Ok(Value::Null), "manifest root"),
            (
                Ok(json!({"contractVersion": injected})),
                "unsupported contractVersion",
            ),
            (
                Ok(json!({"contractVersion": contract, "source": {"versionId": "other"}})),
                "source version",
            ),
            (
                Ok(json!({"contractVersion": contract, "publicationRevision": injected})),
                "publicationRevision",
            ),
            (
                Ok(json!({"contractVersion": contract, "publicationRevision": 2})),
                "no valid entry",
            ),
            (
                Ok(
                    json!({"contractVersion": contract, "publicationRevision": 2, "assets": {"zh_CN.zip": {"size": 1, "sha256": injected}}}),
                ),
                "manifest mismatch",
            ),
        ] {
            let transport = FakeTransport::new(vec![]);
            transport.push_json("manifest.json", response);
            let stats = DownloadStats {
                bytes: 1,
                sha256: "abc".into(),
            };
            let error = verify_release_manifest(&transport, &spec, &tag, stats, 100)
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains(expected), "{error}");
            for needle in ["secret", "forged", "github.com", "datarev-"] {
                assert!(!error.contains(needle), "{error}");
            }
            assert!(!error.contains(['\r', '\n']));
        }
    }

    #[tokio::test]
    async fn manifest_shape_errors_fail_closed() {
        for (name, manifest, needle) in [
            (
                "bad contract",
                json!({"contractVersion": "unknown"}),
                "unsupported contractVersion",
            ),
            (
                "root not object",
                Value::Null,
                "manifest root must be an object",
            ),
            (
                "version mismatch",
                json!({"contractVersion": "prts-mcp-data/v1", "source": {"versionId": "other"}}),
                "does not match release tag",
            ),
            (
                "no asset entry",
                json!({"contractVersion": "prts-mcp-data/v1", "source": {"versionId": VID}, "assets": {}}),
                "no valid entry",
            ),
        ] {
            let (_dir, spec) = temp_spec_bare("manifest-shape");
            let spec = spec_verify(&spec, true);
            std::fs::create_dir_all(spec.local_zip.parent().unwrap()).unwrap();
            std::fs::write(&spec.local_zip, "old").unwrap();
            let transport = FakeTransport::new(vec![]);
            transport.push_json(
                "releases?per_page=100",
                Ok(json!([
                    {"tag_name": format!("data-{VID}"),
                     "assets": [{"name": "zh_CN.zip", "browser_download_url": "https://github.com/asset"}]},
                ])),
            );
            transport.push_download("github.com/asset", Ok(story_zip_bytes()));
            transport.push_json("manifest.json", Ok(manifest));
            let result = sync_release(&transport, &spec, true).await;
            assert_eq!(result.status, SyncStatus::OfflineFallback, "{name}");
            assert!(result.error.unwrap().contains(needle), "{name}");
            assert_eq!(
                std::fs::read_to_string(&spec.local_zip).unwrap(),
                "old",
                "{name}"
            );
        }
    }

    #[tokio::test]
    async fn manifest_size_or_sha_mismatch_keeps_old_zip() {
        let (_dir, spec) = temp_spec_bare("manifest-mismatch");
        let spec = spec_verify(&spec, true);
        std::fs::create_dir_all(spec.local_zip.parent().unwrap()).unwrap();
        std::fs::write(&spec.local_zip, "old").unwrap();
        let transport = FakeTransport::new(vec![]);
        transport.push_json(
            "releases?per_page=100",
            Ok(json!([
                {"tag_name": format!("data-{VID}"),
                 "assets": [{"name": "zh_CN.zip", "browser_download_url": "https://github.com/asset"}]},
            ])),
        );
        transport.push_download("github.com/asset", Ok(story_zip_bytes()));
        transport.push_json(
            "manifest.json",
            Ok(json!({
                "contractVersion": "prts-mcp-data/v1",
                "source": {"versionId": VID},
                "assets": {"zh_CN.zip": {"size": 3, "sha256": "bad"}},
            })),
        );
        let result = sync_release(&transport, &spec, true).await;
        assert_eq!(result.status, SyncStatus::OfflineFallback);
        assert!(result.error.unwrap().contains("manifest mismatch"));
        assert_eq!(std::fs::read_to_string(&spec.local_zip).unwrap(), "old");
    }

    #[tokio::test]
    async fn manifest_mismatch_precedes_zip_inspection() {
        let (dir, mut spec) = temp_spec("manifest-before-zip");
        spec.verify_manifest = true;
        let transport = FakeTransport::new(vec![]);
        let payload = b"invalid zip";
        transport.push_download("github.com/asset", Ok(payload.to_vec()));
        transport.push_json(
            "manifest.json",
            Ok(json!({
                "contractVersion": "prts-mcp-data/v1",
                "assets": {"zh_CN.zip": {"size": payload.len(), "sha256": "0".repeat(64)}},
            })),
        );
        let err = download_release_asset(
            &transport,
            &spec,
            "data-test",
            "https://github.com/asset",
            1000,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("manifest mismatch"), "{err}");
        assert_eq!(transport.remaining(), 0);
        assert_eq!(
            std::fs::read_dir(spec.local_zip.parent().unwrap())
                .unwrap()
                .count(),
            0
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn downloaded_zip_missing_entries_is_rejected() {
        let (_dir, spec) = temp_spec("download-invalid");
        let transport = FakeTransport::new(vec![]);
        transport.push_json(
            "releases?per_page=100",
            Ok(json!([
                {"tag_name": format!("data-{VID}"),
                 "assets": [{"name": "zh_CN.zip", "browser_download_url": "https://github.com/asset"}]},
            ])),
        );
        // Download serves a zip WITHOUT the required story entries.
        let mut bytes = Vec::new();
        {
            use std::io::Write as _;
            let mut cursor = std::io::Cursor::new(&mut bytes);
            let mut zip = zip::ZipWriter::new(&mut cursor);
            let options: zip::write::SimpleFileOptions = zip::write::FileOptions::default();
            zip.start_file("wrong/path.json", options).unwrap();
            zip.write_all(b"{}").unwrap();
            zip.finish().unwrap();
        }
        transport.push_download("github.com/asset", Ok(bytes));
        let result = sync_release(&transport, &spec, true).await;
        assert_eq!(result.status, SyncStatus::NoData);
        assert!(result
            .error
            .as_deref()
            .unwrap()
            .contains("missing required entries"));
        assert!(!spec.local_zip.exists());
    }

    #[tokio::test]
    async fn metadata_commit_failure_restores_previous_release_zip() {
        let (dir, spec) = temp_spec("meta-commit-rollback");
        std::fs::create_dir_all(spec.local_zip.parent().unwrap()).unwrap();
        std::fs::write(&spec.local_zip, b"previous-zip-bytes").unwrap();
        let meta_path = release_cache_path(&spec);
        let hook_meta_path = meta_path.clone();

        let transport = FakeTransport::new(vec![]);
        transport.push_download("github.com/asset", Ok(story_zip_bytes()));
        let err = download_release_asset_with_meta_hook(
            &transport,
            &spec,
            &format!("data-{VID}"),
            "https://github.com/asset",
            1000,
            move || {
                // Creating a directory at release_meta.json AFTER staging
                // forces `staged_meta.commit()` rename() to fail so the
                // archive rollback path in `commit_release_pair` executes.
                std::fs::create_dir_all(&hook_meta_path).unwrap();
            },
        )
        .await
        .expect_err("metadata commit over directory must fail");
        assert!(matches!(err, SyncError::Io(_)), "{err}");
        assert_eq!(
            std::fs::read(&spec.local_zip).unwrap(),
            b"previous-zip-bytes",
            "previous ZIP must be restored when metadata publication fails"
        );
        assert!(
            meta_path.is_dir(),
            "existing metadata destination untouched"
        );
        // No leaked .tmp or .bak files in the archive directory.
        let entries: Vec<_> = std::fs::read_dir(spec.local_zip.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            entries.len(),
            2,
            "unexpected temp/backup leftovers: {entries:?}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn abort_during_metadata_staging_cleans_up_downloaded_zip_and_staged_meta() {
        use std::sync::mpsc;
        use std::time::Duration;

        let (dir, spec) = temp_spec("abort-meta-stage");
        std::fs::create_dir_all(spec.local_zip.parent().unwrap()).unwrap();
        std::fs::write(&spec.local_zip, b"previous-zip-bytes").unwrap();

        let transport = std::sync::Arc::new(FakeTransport::new(vec![]));
        transport.push_download("github.com/asset", Ok(story_zip_bytes()));

        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();

        let task_spec = spec.clone();
        let task_transport = std::sync::Arc::clone(&transport);
        let handle = tokio::spawn(async move {
            download_release_asset_with_meta_hook(
                task_transport.as_ref(),
                &task_spec,
                &format!("data-{VID}"),
                "https://github.com/asset",
                1000,
                move || {
                    let _ = started_tx.send(());
                    let _ = release_rx.recv_timeout(Duration::from_secs(5));
                    let _ = done_tx.send(());
                },
            )
            .await
        });

        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("metadata staging should start after zip download");
        handle.abort();
        let _ = handle.await;

        let _ = release_tx.send(());
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("detached staging worker should finish");
        let archive_dir = spec.local_zip.parent().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::fs::read_dir(archive_dir).unwrap().count() > 1
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        assert_eq!(
            std::fs::read(&spec.local_zip).unwrap(),
            b"previous-zip-bytes",
            "aborted download must preserve previous ZIP"
        );
        let entries: Vec<_> = std::fs::read_dir(archive_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            entries,
            vec!["zh_CN.zip"],
            "downloaded tmp ZIP and staged meta must be cleaned up"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn directory_destination_is_rejected_without_relocating_contents() {
        let (dir, spec) = temp_spec("dir-destination");
        std::fs::create_dir_all(&spec.local_zip).unwrap();
        let sentinel = spec.local_zip.join("keep.txt");
        std::fs::write(&sentinel, b"do-not-move").unwrap();

        let transport = FakeTransport::new(vec![]);
        transport.push_download("github.com/asset", Ok(story_zip_bytes()));
        let err = download_release_asset(
            &transport,
            &spec,
            &format!("data-{VID}"),
            "https://github.com/asset",
            1000,
        )
        .await
        .expect_err("directory destination must be rejected");
        assert!(matches!(err, SyncError::Io(_)), "{err}");
        assert!(spec.local_zip.is_dir(), "directory must remain intact");
        assert_eq!(
            std::fs::read(&sentinel).unwrap(),
            b"do-not-move",
            "directory contents must not be moved or deleted"
        );
        let entries: Vec<_> = std::fs::read_dir(spec.local_zip.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            entries,
            vec!["zh_CN.zip"],
            "no temp or backup files should remain"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn pending_rollback_blocks_stale_cache_until_restored() {
        let (dir, spec) = temp_spec("pending-rollback-reconcile");
        std::fs::create_dir_all(spec.local_zip.parent().unwrap()).unwrap();
        let old_zip = story_zip_bytes();
        let mut new_zip = Vec::new();
        {
            use std::io::Write as _;
            let mut cursor = std::io::Cursor::new(&mut new_zip);
            let mut zip = zip::ZipWriter::new(&mut cursor);
            let options: zip::write::SimpleFileOptions = zip::write::FileOptions::default();
            zip.start_file("zh_CN/gamedata/excel/story_review_table.json", options)
                .unwrap();
            zip.write_all(br#"{"newer":true}"#).unwrap();
            zip.start_file("zh_CN/storyinfo.json", options).unwrap();
            zip.write_all(br#"{"newer":true}"#).unwrap();
            zip.finish().unwrap();
        }

        // Fresh metadata still describes the old generation while an
        // uncommitted journal + backup hold the old ZIP.
        save_release_meta(
            &spec,
            &CacheMeta {
                repo: spec.repo_slug(),
                branch: "releases".into(),
                commit_sha: VID.into(),
                fetched_at: now_iso(),
                files: vec![spec.asset_name.clone()],
            },
        )
        .await
        .unwrap();
        let prev_meta_sha = crate::storage::digest::hash_file(&release_cache_path(&spec)).unwrap();
        let backup_name = format!(".zh_CN.zip.rollback-{}.bak", random_suffix());
        let backup_path = spec.local_zip.parent().unwrap().join(&backup_name);
        std::fs::write(&backup_path, &old_zip).unwrap();
        let journal_path = rollback_journal_path(&spec.local_zip);
        super::super::primitives::atomic_write_json(
            &journal_path,
            &serde_json::to_value(&RollbackJournal {
                backup: Some(backup_name.clone()),
                previous_zip_sha256: Some(sha256_bytes(&old_zip)),
                previous_meta_sha256: Some(prev_meta_sha),
                target_meta_sha256: "uncommitted-target-sha".into(),
                target_zip_sha256: sha256_bytes(&new_zip),
            })
            .unwrap(),
        )
        .unwrap();

        // While local_zip cannot be replaced (non-empty directory), subsequent
        // sync attempts must fail closed and keep both backup and journal.
        std::fs::create_dir_all(&spec.local_zip).unwrap();
        std::fs::write(spec.local_zip.join("blocker"), b"x").unwrap();
        let transport = FakeTransport::new(vec![]);
        let blocked = sync_release(&transport, &spec, false).await;
        assert_eq!(blocked.status, SyncStatus::NoData);
        assert_eq!(blocked.commit_sha, None);
        assert!(
            blocked
                .error
                .as_deref()
                .is_some_and(|e| e.starts_with(ROLLBACK_FAILED_PREFIX)),
            "unexpected error: {:?}",
            blocked.error
        );
        assert!(
            backup_path.is_file(),
            "pending rollback backup must remain preserved while restoration fails"
        );
        assert!(
            journal_path.is_file(),
            "pending rollback journal must remain preserved while restoration fails"
        );

        // Once local_zip is replaceable (holding the mismatched newer ZIP),
        // the next sync reconciles the backup first and restores the old ZIP
        // before trusting the fresh metadata.
        std::fs::remove_dir_all(&spec.local_zip).unwrap();
        std::fs::write(&spec.local_zip, &new_zip).unwrap();
        let recovered = sync_release(&transport, &spec, false).await;
        assert_eq!(recovered.status, SyncStatus::UpToDate);
        assert_eq!(recovered.commit_sha.as_deref(), Some(VID));
        assert_eq!(
            std::fs::read(&spec.local_zip).unwrap(),
            old_zip,
            "reconciled archive must match the restored previous generation"
        );
        assert!(
            !backup_path.exists(),
            "pending rollback backup must be cleared after restoration"
        );
        assert!(
            !journal_path.exists(),
            "pending rollback journal must be cleared after restoration"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn committed_release_with_leftover_backup_keeps_new_archive() {
        let (dir, spec) = temp_spec("committed-leftover-backup");
        std::fs::create_dir_all(spec.local_zip.parent().unwrap()).unwrap();
        let old_zip = story_zip_bytes();
        let mut new_zip = Vec::new();
        {
            use std::io::Write as _;
            let mut cursor = std::io::Cursor::new(&mut new_zip);
            let mut zip = zip::ZipWriter::new(&mut cursor);
            let options: zip::write::SimpleFileOptions = zip::write::FileOptions::default();
            zip.start_file("zh_CN/gamedata/excel/story_review_table.json", options)
                .unwrap();
            zip.write_all(br#"{"committed":true}"#).unwrap();
            zip.start_file("zh_CN/storyinfo.json", options).unwrap();
            zip.write_all(br#"{"committed":true}"#).unwrap();
            zip.finish().unwrap();
        }

        // Simulate crash / failed backup removal AFTER both local_zip and
        // release_meta.json committed for the newer generation.
        const VID_NEW: &str = "2026-04-02-00-00-00-bbbb22";
        std::fs::write(&spec.local_zip, &new_zip).unwrap();
        let committed_meta = CacheMeta {
            repo: spec.repo_slug(),
            branch: "releases".into(),
            commit_sha: VID_NEW.into(),
            fetched_at: now_iso(),
            files: vec![spec.asset_name.clone()],
        };
        save_release_meta(&spec, &committed_meta).await.unwrap();
        let committed_meta_sha =
            crate::storage::digest::hash_file(&release_cache_path(&spec)).unwrap();

        let backup_name = format!(".zh_CN.zip.rollback-{}.bak", random_suffix());
        let backup_path = spec.local_zip.parent().unwrap().join(&backup_name);
        std::fs::write(&backup_path, &old_zip).unwrap();
        let journal_path = rollback_journal_path(&spec.local_zip);
        super::super::primitives::atomic_write_json(
            &journal_path,
            &serde_json::to_value(&RollbackJournal {
                backup: Some(backup_name.clone()),
                previous_zip_sha256: Some(sha256_bytes(&old_zip)),
                previous_meta_sha256: Some("previous-meta-sha".into()),
                target_meta_sha256: committed_meta_sha,
                target_zip_sha256: sha256_bytes(&new_zip),
            })
            .unwrap(),
        )
        .unwrap();

        let transport = FakeTransport::new(vec![]);
        let res = sync_release(&transport, &spec, false).await;
        assert_eq!(res.status, SyncStatus::UpToDate);
        assert_eq!(res.commit_sha.as_deref(), Some(VID_NEW));
        assert_eq!(
            std::fs::read(&spec.local_zip).unwrap(),
            new_zip,
            "committed archive must NEVER be reverted to the stale backup"
        );
        assert!(
            !backup_path.exists(),
            "stale backup from committed release must be removed"
        );
        assert!(
            !journal_path.exists(),
            "journal from committed release must be removed"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn interrupted_hard_link_backup_removes_redundant_link_without_leak() {
        let (dir, spec) = temp_spec("interrupted-hard-link-backup");
        std::fs::create_dir_all(spec.local_zip.parent().unwrap()).unwrap();
        let old_zip = story_zip_bytes();
        std::fs::write(&spec.local_zip, &old_zip).unwrap();
        save_release_meta(
            &spec,
            &CacheMeta {
                repo: spec.repo_slug(),
                branch: "releases".into(),
                commit_sha: VID.into(),
                fetched_at: now_iso(),
                files: vec![spec.asset_name.clone()],
            },
        )
        .await
        .unwrap();

        let prev_meta_sha = crate::storage::digest::hash_file(&release_cache_path(&spec)).unwrap();
        // Simulate interruption after publishing the journal with a hard-linked
        // backup but before replacing `local_zip` (same inode on POSIX).
        let backup_name = format!(".zh_CN.zip.rollback-{}.bak", random_suffix());
        let backup_path = spec.local_zip.parent().unwrap().join(&backup_name);
        if std::fs::hard_link(&spec.local_zip, &backup_path).is_err() {
            // Filesystems without hard-link support fall back to copy.
            std::fs::copy(&spec.local_zip, &backup_path).unwrap();
        }
        let journal_path = rollback_journal_path(&spec.local_zip);
        super::super::primitives::atomic_write_json(
            &journal_path,
            &serde_json::to_value(&RollbackJournal {
                backup: Some(backup_name.clone()),
                previous_zip_sha256: Some(sha256_bytes(&old_zip)),
                previous_meta_sha256: Some(prev_meta_sha),
                target_meta_sha256: "uncommitted-target-sha".into(),
                target_zip_sha256: "target-zip-sha".into(),
            })
            .unwrap(),
        )
        .unwrap();

        let transport = FakeTransport::new(vec![]);
        let res = sync_release(&transport, &spec, false).await;
        assert_eq!(res.status, SyncStatus::UpToDate);
        assert_eq!(res.commit_sha.as_deref(), Some(VID));
        assert_eq!(std::fs::read(&spec.local_zip).unwrap(), old_zip);
        assert!(
            !backup_path.exists(),
            "redundant hard link must be explicitly unlinked, not left behind by POSIX rename no-op"
        );
        assert!(!journal_path.exists(), "reconciled journal must be removed");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn unreadable_metadata_during_recovery_preserves_committed_archive() {
        let (dir, spec) = temp_spec("unreadable-meta-recovery");
        std::fs::create_dir_all(spec.local_zip.parent().unwrap()).unwrap();
        let old_zip = story_zip_bytes();
        let new_zip = b"committed-newer-archive".to_vec();
        std::fs::write(&spec.local_zip, &new_zip).unwrap();

        // Replace release_meta.json with a directory so reading metadata fails
        // with an indeterminate I/O error rather than NotFound.
        std::fs::create_dir_all(release_cache_path(&spec)).unwrap();
        let backup_name = format!(".zh_CN.zip.rollback-{}.bak", random_suffix());
        let backup_path = spec.local_zip.parent().unwrap().join(&backup_name);
        std::fs::write(&backup_path, &old_zip).unwrap();
        let journal_path = rollback_journal_path(&spec.local_zip);
        super::super::primitives::atomic_write_json(
            &journal_path,
            &serde_json::to_value(&RollbackJournal {
                backup: Some(backup_name.clone()),
                previous_zip_sha256: Some(sha256_bytes(&old_zip)),
                previous_meta_sha256: None,
                target_meta_sha256: "committed-target-sha".into(),
                target_zip_sha256: sha256_bytes(&new_zip),
            })
            .unwrap(),
        )
        .unwrap();

        let transport = FakeTransport::new(vec![]);
        let res = sync_release(&transport, &spec, false).await;
        assert_eq!(res.status, SyncStatus::NoData);
        assert_eq!(res.commit_sha, None);
        assert_eq!(
            std::fs::read(&spec.local_zip).unwrap(),
            new_zip,
            "indeterminate metadata read error must never overwrite the live archive"
        );
        assert!(backup_path.is_file(), "backup must remain preserved");
        assert!(journal_path.is_file(), "journal must remain preserved");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn stale_rollback_journal_does_not_revert_newer_shared_volume_release() {
        let (dir, spec) = temp_spec("shared-volume-newer-release");
        std::fs::create_dir_all(spec.local_zip.parent().unwrap()).unwrap();
        const VID_THIRD: &str = "2026-04-03-00-00-00-cccc33";
        let old_zip = story_zip_bytes();
        let mut third_zip = Vec::new();
        {
            use std::io::Write as _;
            let mut cursor = std::io::Cursor::new(&mut third_zip);
            let mut zip = zip::ZipWriter::new(&mut cursor);
            let options: zip::write::SimpleFileOptions = zip::write::FileOptions::default();
            zip.start_file("zh_CN/gamedata/excel/story_review_table.json", options)
                .unwrap();
            zip.write_all(br#"{"third":true}"#).unwrap();
            zip.start_file("zh_CN/storyinfo.json", options).unwrap();
            zip.write_all(br#"{"third":true}"#).unwrap();
            zip.finish().unwrap();
        }
        std::fs::write(&spec.local_zip, &third_zip).unwrap();
        save_release_meta(
            &spec,
            &CacheMeta {
                repo: spec.repo_slug(),
                branch: "releases".into(),
                commit_sha: VID_THIRD.into(),
                fetched_at: now_iso(),
                files: vec![spec.asset_name.clone()],
            },
        )
        .await
        .unwrap();

        // Stale journal from an earlier interrupted writer whose previous and
        // target metadata hashes both differ from the shared-volume writer's
        // published `VID_THIRD`.
        let backup_name = format!(".zh_CN.zip.rollback-{}.bak", random_suffix());
        let backup_path = spec.local_zip.parent().unwrap().join(&backup_name);
        std::fs::write(&backup_path, &old_zip).unwrap();
        let journal_path = rollback_journal_path(&spec.local_zip);
        super::super::primitives::atomic_write_json(
            &journal_path,
            &serde_json::to_value(&RollbackJournal {
                backup: Some(backup_name.clone()),
                previous_zip_sha256: Some(sha256_bytes(&old_zip)),
                previous_meta_sha256: Some("old-meta-sha".into()),
                target_meta_sha256: "interrupted-target-meta-sha".into(),
                target_zip_sha256: "interrupted-target-zip-sha".into(),
            })
            .unwrap(),
        )
        .unwrap();

        let transport = FakeTransport::new(vec![]);
        let res = sync_release(&transport, &spec, false).await;
        assert_eq!(res.status, SyncStatus::UpToDate);
        assert_eq!(res.commit_sha.as_deref(), Some(VID_THIRD));
        assert_eq!(
            std::fs::read(&spec.local_zip).unwrap(),
            third_zip,
            "stale journal must never revert a newer release published by another writer"
        );
        assert!(!backup_path.exists());
        assert!(!journal_path.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn interrupted_recovery_after_backup_restoration_is_idempotent() {
        let (dir, spec) = temp_spec("idempotent-recovery");
        std::fs::create_dir_all(spec.local_zip.parent().unwrap()).unwrap();
        let old_zip = story_zip_bytes();
        std::fs::write(&spec.local_zip, &old_zip).unwrap();
        save_release_meta(
            &spec,
            &CacheMeta {
                repo: spec.repo_slug(),
                branch: "releases".into(),
                commit_sha: VID.into(),
                fetched_at: now_iso(),
                files: vec![spec.asset_name.clone()],
            },
        )
        .await
        .unwrap();
        let prev_meta_sha = crate::storage::digest::hash_file(&release_cache_path(&spec)).unwrap();

        // Backup was already renamed back onto `local_zip` right before a
        // crash prior to deleting the journal.
        let journal_path = rollback_journal_path(&spec.local_zip);
        super::super::primitives::atomic_write_json(
            &journal_path,
            &serde_json::to_value(&RollbackJournal {
                backup: Some(format!(".zh_CN.zip.rollback-{}.bak", random_suffix())),
                previous_zip_sha256: Some(sha256_bytes(&old_zip)),
                previous_meta_sha256: Some(prev_meta_sha),
                target_meta_sha256: "uncommitted-target-sha".into(),
                target_zip_sha256: "uncommitted-target-zip-sha".into(),
            })
            .unwrap(),
        )
        .unwrap();

        let transport = FakeTransport::new(vec![]);
        let res = sync_release(&transport, &spec, false).await;
        assert_eq!(res.status, SyncStatus::UpToDate);
        assert_eq!(res.commit_sha.as_deref(), Some(VID));
        assert_eq!(std::fs::read(&spec.local_zip).unwrap(), old_zip);
        assert!(
            !journal_path.exists(),
            "idempotent recovery must clear the leftover journal"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn orphaned_backup_without_journal_is_swept_under_release_lock() {
        let (dir, spec) = temp_spec("orphan-backup-sweep");
        std::fs::create_dir_all(spec.local_zip.parent().unwrap()).unwrap();
        let old_zip = story_zip_bytes();
        std::fs::write(&spec.local_zip, &old_zip).unwrap();
        save_release_meta(
            &spec,
            &CacheMeta {
                repo: spec.repo_slug(),
                branch: "releases".into(),
                commit_sha: VID.into(),
                fetched_at: now_iso(),
                files: vec![spec.asset_name.clone()],
            },
        )
        .await
        .unwrap();
        let orphan_path = spec
            .local_zip
            .parent()
            .unwrap()
            .join(format!(".zh_CN.zip.rollback-{}.bak", random_suffix()));
        let manual_path = spec
            .local_zip
            .parent()
            .unwrap()
            .join(".zh_CN.zip.rollback-manual.bak");
        let non_rfc4122_path = spec
            .local_zip
            .parent()
            .unwrap()
            .join(".zh_CN.zip.rollback-00000000000040000000000000000000.bak");
        std::fs::write(&orphan_path, &old_zip).unwrap();
        std::fs::write(&manual_path, b"operator-backup").unwrap();
        std::fs::write(&non_rfc4122_path, b"non-rfc4122-backup").unwrap();

        let transport = FakeTransport::new(vec![]);
        let res = sync_release(&transport, &spec, false).await;
        assert_eq!(res.status, SyncStatus::UpToDate);
        assert_eq!(res.commit_sha.as_deref(), Some(VID));
        assert!(
            !orphan_path.exists(),
            "orphaned UUIDv4 backup from interrupted pre-journal preparation must be swept"
        );
        assert!(
            manual_path.is_file(),
            "operator backup with non-UUID suffix must NEVER be deleted by orphan sweep"
        );
        assert!(
            non_rfc4122_path.is_file(),
            "non-RFC4122 variant UUID suffix must NEVER be deleted by orphan sweep"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn recovery_rejects_mismatched_backup_digest_and_unrelated_live_archive() {
        let (dir, spec) = temp_spec("recovery-digest-and-unrelated");
        std::fs::create_dir_all(spec.local_zip.parent().unwrap()).unwrap();
        let old_zip = story_zip_bytes();
        let target_zip = b"target-uncommitted-zip".to_vec();
        let unrelated_zip = b"unrelated-other-writer-zip".to_vec();
        save_release_meta(
            &spec,
            &CacheMeta {
                repo: spec.repo_slug(),
                branch: "releases".into(),
                commit_sha: VID.into(),
                fetched_at: now_iso(),
                files: vec![spec.asset_name.clone()],
            },
        )
        .await
        .unwrap();
        let prev_meta_sha = crate::storage::digest::hash_file(&release_cache_path(&spec)).unwrap();

        // Case 1: Backup file was tampered with (digest does not match previous_zip_sha256).
        let backup_name = format!(".zh_CN.zip.rollback-{}.bak", random_suffix());
        let backup_path = spec.local_zip.parent().unwrap().join(&backup_name);
        std::fs::write(&spec.local_zip, &target_zip).unwrap();
        std::fs::write(&backup_path, b"corrupted-backup-bytes").unwrap();
        let journal_path = rollback_journal_path(&spec.local_zip);
        super::super::primitives::atomic_write_json(
            &journal_path,
            &serde_json::to_value(&RollbackJournal {
                backup: Some(backup_name.clone()),
                previous_zip_sha256: Some(sha256_bytes(&old_zip)),
                previous_meta_sha256: Some(prev_meta_sha.clone()),
                target_meta_sha256: "uncommitted-target-meta".into(),
                target_zip_sha256: sha256_bytes(&target_zip),
            })
            .unwrap(),
        )
        .unwrap();
        let transport = FakeTransport::new(vec![]);
        let bad_backup = sync_release(&transport, &spec, false).await;
        assert_eq!(bad_backup.status, SyncStatus::NoData);
        assert_eq!(std::fs::read(&spec.local_zip).unwrap(), target_zip);
        assert!(backup_path.is_file());
        assert!(journal_path.is_file());

        // Case 2: Live archive matches neither previous nor target digest while
        // metadata still matches previous_meta_sha256: preserve unrelated live
        // archive AND fail closed without discarding backup or journal.
        std::fs::write(&backup_path, &old_zip).unwrap();
        std::fs::write(&spec.local_zip, &unrelated_zip).unwrap();
        let mismatched = sync_release(&transport, &spec, false).await;
        assert_eq!(mismatched.status, SyncStatus::NoData);
        assert_eq!(std::fs::read(&spec.local_zip).unwrap(), unrelated_zip);
        assert!(backup_path.is_file());
        assert!(journal_path.is_file());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn hard_link_fallback_recognizes_unsupported_and_permission_denied() {
        assert!(is_hard_link_fallback_error(&std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "unsupported"
        )));
        assert!(is_hard_link_fallback_error(&std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "eperm"
        )));
        assert!(!is_hard_link_fallback_error(&std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "missing"
        )));
        #[cfg(windows)]
        {
            assert!(is_hard_link_fallback_error(
                &std::io::Error::from_raw_os_error(1)
            ));
            assert!(is_hard_link_fallback_error(
                &std::io::Error::from_raw_os_error(50)
            ));
        }
    }
}
