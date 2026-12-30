//! Shared sync-layer filesystem primitives — port of TS `sync/primitives.ts`
//! plus the ISO-8601 helpers the cache freshness check needs.

use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::types::SyncError;

/// Serialize pre-resolved activation paths with forward slashes, using "." for the root.
pub(super) fn relative_path(from: &Path, to: &Path) -> String {
    if let Ok(rel) = to.strip_prefix(from) {
        let text = rel.to_string_lossy().replace('\\', "/");
        if text.is_empty() {
            return ".".to_string();
        }
        return text;
    }
    to.to_string_lossy().replace('\\', "/")
}

fn uuid_nodash() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn stage_atomic_write_json(
    path: &Path,
    data: &Value,
    create_parent: bool,
) -> Result<PathBuf, SyncError> {
    let tmp = path.with_file_name(format!(
        ".{}.{}.tmp",
        path.file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default(),
        uuid_nodash()
    ));
    if create_parent {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let bytes = serde_json::to_vec_pretty(data).map_err(|e| SyncError::message(e.to_string()))?;
    let result = (|| {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        Ok(())
    })();
    if let Err(err) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(SyncError::Io(err));
    }
    Ok(tmp)
}

/// Write JSON via tmp-file + atomic rename so readers never see a partial
/// file. Byte shape matches the oracle: `JSON.stringify(data, null, 2)` with
/// no trailing newline, tmp name `.<basename>.<uuid-nodash>.tmp`.
pub fn atomic_write_json(path: &Path, data: &Value) -> Result<(), SyncError> {
    let tmp = stage_atomic_write_json(path, data, true)?;
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(SyncError::Io(err));
    }
    Ok(())
}

/// Staged, `sync_all()`-flushed JSON temp file ready for a synchronous atomic
/// rename on the caller's task under a held publication lease. Dropping without
/// calling [`commit`] removes the temporary file automatically.
pub(crate) struct StagedJsonFile {
    tmp: Option<PathBuf>,
    dest: PathBuf,
}

impl StagedJsonFile {
    pub(crate) fn commit(mut self) -> Result<(), SyncError> {
        let Some(tmp) = self.tmp.take() else {
            return Ok(());
        };
        if let Err(err) = std::fs::rename(&tmp, &self.dest) {
            let _ = std::fs::remove_file(&tmp);
            return Err(SyncError::Io(err));
        }
        Ok(())
    }
}

/// Cooperative cancellation probe shared with [`UnpublishedDirGuard::with_dir_blocking`]
/// workers: triggers on either task drop/abort (`guard_cancelled`) or scoped
/// sync job cancellation (`Control::cancel`).
pub(super) struct StagingCancel {
    guard_cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    job_control: Option<std::sync::Arc<super::control::Control>>,
}

impl StagingCancel {
    pub(super) fn is_cancelled(&self) -> bool {
        self.guard_cancelled
            .load(std::sync::atomic::Ordering::Acquire)
            || self
                .job_control
                .as_ref()
                .is_some_and(|control| control.cancelled())
    }
}

/// RAII guard for unpublished staging or activation directories. Normal error
/// and idempotent early-exit paths should await [`Self::cleanup_now`] to keep
/// directory removal off Tokio worker threads. Ownership remains in the shared
/// slot across `.await`: if the task is cancelled or dropped during runtime
/// shutdown while a blocking step is queued or in progress, [`Drop`] signals
/// cooperative cancellation first so long copies stop between entries, then
/// acquires the slot lock and completes directory removal synchronously before
/// any enclosing lock/lease is released.
pub(super) struct UnpublishedDirGuard {
    slot: std::sync::Arc<std::sync::Mutex<Option<PathBuf>>>,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl UnpublishedDirGuard {
    pub(super) fn new(dir: Option<PathBuf>) -> Self {
        Self {
            slot: std::sync::Arc::new(std::sync::Mutex::new(dir)),
            cancelled: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    pub(super) fn replace(&mut self, dir: PathBuf) {
        *self.slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir);
    }

    pub(super) fn disarm(&mut self) {
        *self.slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn remove_locked(slot: &std::sync::Mutex<Option<PathBuf>>) {
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(dir) = guard.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    pub(super) async fn with_dir_blocking<F, T>(&self, f: F) -> Result<T, SyncError>
    where
        F: FnOnce(&Path, &StagingCancel) -> Result<T, SyncError> + Send + 'static,
        T: Send + 'static,
    {
        let slot = std::sync::Arc::clone(&self.slot);
        let cancel = StagingCancel {
            guard_cancelled: std::sync::Arc::clone(&self.cancelled),
            job_control: super::control::current(),
        };
        tokio::task::spawn_blocking(move || {
            let guard = slot.lock().unwrap_or_else(|e| e.into_inner());
            if cancel.is_cancelled() {
                return Err(SyncError::message("staging cancelled"));
            }
            let Some(dir) = guard.as_deref() else {
                return Err(SyncError::message("staging cancelled"));
            };
            f(dir, &cancel)
        })
        .await
        .map_err(|err| SyncError::message(format!("staging task failed: {err}")))?
    }

    pub(super) async fn cleanup_now(self) {
        let slot = std::sync::Arc::clone(&self.slot);
        let _ = tokio::task::spawn_blocking(move || {
            Self::remove_locked(&slot);
        })
        .await;
    }
}

impl Drop for UnpublishedDirGuard {
    fn drop(&mut self) {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::Release);
        Self::remove_locked(&self.slot);
    }
}

impl Drop for StagedJsonFile {
    fn drop(&mut self) {
        if let Some(tmp) = self.tmp.take() {
            let _ = std::fs::remove_file(tmp);
        }
    }
}

enum AsyncStageState {
    Pending,
    Ready(PathBuf),
    Cancelled,
}

struct AsyncStageGuard {
    state: std::sync::Arc<std::sync::Mutex<AsyncStageState>>,
    disarmed: bool,
}

impl Drop for AsyncStageGuard {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        if let Ok(mut guard) = self.state.lock() {
            let prev = std::mem::replace(&mut *guard, AsyncStageState::Cancelled);
            if let AsyncStageState::Ready(tmp) = prev {
                let _ = std::fs::remove_file(tmp);
            }
        }
    }
}

pub(super) async fn stage_atomic_write_json_async_with_hook<F>(
    path: PathBuf,
    data: Value,
    after_stage: F,
) -> Result<StagedJsonFile, SyncError>
where
    F: FnOnce() + Send + 'static,
{
    stage_atomic_write_json_async_inner(path, data, true, after_stage).await
}

async fn stage_atomic_write_json_async_inner<F>(
    path: PathBuf,
    data: Value,
    create_parent: bool,
    after_stage: F,
) -> Result<StagedJsonFile, SyncError>
where
    F: FnOnce() + Send + 'static,
{
    let state = std::sync::Arc::new(std::sync::Mutex::new(AsyncStageState::Pending));
    let mut guard = AsyncStageGuard {
        state: std::sync::Arc::clone(&state),
        disarmed: false,
    };
    let stage_path = path.clone();
    let worker_state = std::sync::Arc::clone(&state);
    let tmp = tokio::task::spawn_blocking(move || {
        if matches!(
            *worker_state.lock().expect("async stage lock"),
            AsyncStageState::Cancelled
        ) {
            return Err(SyncError::message("atomic_write_json cancelled"));
        }
        let tmp = stage_atomic_write_json(&stage_path, &data, create_parent)?;
        after_stage();
        let mut s = worker_state.lock().expect("async stage lock");
        match *s {
            AsyncStageState::Cancelled => {
                drop(s);
                let _ = std::fs::remove_file(&tmp);
                Err(SyncError::message("atomic_write_json cancelled"))
            }
            AsyncStageState::Pending | AsyncStageState::Ready(_) => {
                *s = AsyncStageState::Ready(tmp.clone());
                Ok(tmp)
            }
        }
    })
    .await
    .map_err(|e| SyncError::message(format!("atomic_write_json worker failed: {e}")))??;

    // Transfer ownership of the staged file to StagedJsonFile so the caller
    // can commit synchronously under its publication lease (or drop cleanly).
    guard.disarmed = true;
    Ok(StagedJsonFile {
        tmp: Some(tmp),
        dest: path,
    })
}

/// Stage and `sync_all()` a JSON payload on Tokio's blocking pool without
/// touching the destination path yet.
pub(crate) async fn stage_atomic_write_json_async(
    path: PathBuf,
    data: Value,
) -> Result<StagedJsonFile, SyncError> {
    stage_atomic_write_json_async_inner(path, data, true, || {}).await
}

/// Async wrapper keeping synchronous temp-file write + `file.sync_all()` off
/// Tokio worker threads while performing the final atomic rename synchronously
/// on the caller's task. If the future is cancelled/dropped before awaiting
/// completes, the caller's lease may drop without any detached worker ever
/// renaming a stale file over a newer publication, and the staged temp file is
/// cleaned up automatically.
pub(crate) async fn atomic_write_json_async(path: PathBuf, data: Value) -> Result<(), SyncError> {
    stage_atomic_write_json_async(path, data).await?.commit()
}

/// Variant for already-created staging directories: never calls `create_dir_all`,
/// so a write executed inside [`UnpublishedDirGuard::with_dir_blocking`] cannot
/// recreate a removed staging directory.
pub(crate) fn atomic_write_json_existing_dir(path: &Path, data: &Value) -> Result<(), SyncError> {
    let tmp = stage_atomic_write_json(path, data, false)?;
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(SyncError::Io(err));
    }
    Ok(())
}

/// Delete non-kept entries older than the retention window (best-effort).
/// `skip_hidden` keeps dot-prefixed entries — the in-flight staging dirs of a
/// concurrent sync in the same release tree.
pub fn prune_old_trees(
    directory: &Path,
    keep: &HashSet<PathBuf>,
    retention_ms: u128,
    skip_hidden: bool,
) {
    let cutoff_ms = now_ms().saturating_sub(retention_ms as u64) as u128;
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if skip_hidden && name.starts_with('.') {
            continue;
        }
        let candidate = entry.path();
        if keep.contains(&candidate) {
            continue;
        }
        let Ok(info) = std::fs::symlink_metadata(&candidate) else {
            continue;
        };
        let Ok(mtime) = info.modified() else {
            continue;
        };
        if mtime_ms(mtime) >= cutoff_ms {
            continue;
        }
        if info.is_dir() {
            let _ = std::fs::remove_dir_all(&candidate);
        } else {
            let _ = std::fs::remove_file(&candidate);
        }
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn mtime_ms(time: SystemTime) -> u128 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

/// `new Date().toISOString()` — "YYYY-MM-DDTHH:MM:SS.sssZ".
pub fn now_iso() -> String {
    iso_from_unix_ms(now_ms() as i128)
}

pub fn iso_from_unix_ms(ms: i128) -> String {
    let secs = ms.div_euclid(1000);
    let millis = ms.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days as i64);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// `new Date(text).getTime()` for the toISOString shape; None for anything
/// else (mirrors the NaN → not-fresh path in `cacheIsFresh`).
pub fn parse_iso_ms(text: &str) -> Option<i128> {
    let bytes = text.as_bytes();
    let digit = |b: u8| b.is_ascii_digit();
    // YYYY-MM-DDTHH:MM:SS[.fff]Z
    if bytes.len() < 20 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    if bytes[10] != b'T' || bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    let all_digits = |slice: &[u8]| slice.iter().all(|b| digit(*b));
    if !all_digits(&bytes[0..4])
        || !all_digits(&bytes[5..7])
        || !all_digits(&bytes[8..10])
        || !all_digits(&bytes[11..13])
        || !all_digits(&bytes[14..16])
        || !all_digits(&bytes[17..19])
    {
        return None;
    }
    let mut tail = &bytes[19..];
    let mut millis: i128 = 0;
    if tail.first() == Some(&b'.') {
        let fraction_len = tail[1..]
            .iter()
            .position(|b| *b == b'Z')
            .unwrap_or(tail.len());
        let fraction = &tail[1..1 + fraction_len];
        if fraction.is_empty() || !all_digits(fraction) {
            return None;
        }
        let mut scaled = String::from("0.");
        scaled.push_str(std::str::from_utf8(fraction).ok()?);
        millis = (scaled.parse::<f64>().ok()? * 1000.0).round() as i128;
        tail = &tail[1 + fraction_len..];
    }
    if tail != b"Z" {
        return None;
    }
    let year: i64 = std::str::from_utf8(&bytes[0..4]).ok()?.parse().ok()?;
    let month: u32 = std::str::from_utf8(&bytes[5..7]).ok()?.parse().ok()?;
    let day: u32 = std::str::from_utf8(&bytes[8..10]).ok()?.parse().ok()?;
    let hour: i64 = std::str::from_utf8(&bytes[11..13]).ok()?.parse().ok()?;
    let minute: i64 = std::str::from_utf8(&bytes[14..16]).ok()?.parse().ok()?;
    let second: i64 = std::str::from_utf8(&bytes[17..19]).ok()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let days = days_from_civil(year, month, day) as i128;
    Some(
        days * 86_400_000
            + hour as i128 * 3_600_000
            + minute as i128 * 60_000
            + second as i128 * 1000
            + millis,
    )
}

/// Howard Hinnant's civil algorithms.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = if m > 2 { m - 3 } else { m + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + d as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// A short unique suffix in the oracle's shape (`uuid.replaceAll("-", "")`).
pub fn random_suffix() -> String {
    uuid_nodash()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_round_trip_and_rejections() {
        let ms = 1_762_800_000_123i128; // arbitrary instant
        let text = iso_from_unix_ms(ms);
        assert_eq!(parse_iso_ms(&text), Some(ms));
        assert_eq!(
            parse_iso_ms("2099-01-01T00:00:00.000Z"),
            Some(4_070_908_800_000)
        );
        assert_eq!(
            parse_iso_ms("2026-10-11T08:09:10Z"),
            Some(parse_iso_ms("2026-10-11T08:09:10.000Z").unwrap())
        );
        assert_eq!(parse_iso_ms("not a date"), None);
        assert_eq!(parse_iso_ms("2026-13-01T00:00:00Z"), None);
        assert_eq!(parse_iso_ms(""), None);
    }

    #[test]
    fn atomic_write_json_removes_temp_after_rename_failure() {
        let dir = std::env::temp_dir().join(format!("prts-atomic-{}", uuid_nodash()));
        let path = dir.join("meta.json");
        std::fs::create_dir_all(&path).unwrap();
        assert!(matches!(
            atomic_write_json(&path, &Value::Null),
            Err(SyncError::Io(_))
        ));
        assert!(path.is_dir());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn atomic_write_json_is_pretty_without_newline() {
        let dir = std::env::temp_dir().join(format!("prts-atomic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("meta.json");
        let value = serde_json::json!({"repo": "a/b", "files": ["x.zip"], "n": 1});
        atomic_write_json(&path, &value).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            "{\n  \"repo\": \"a/b\",\n  \"files\": [\n    \"x.zip\"\n  ],\n  \"n\": 1\n}"
        );
        assert!(!text.ends_with('\n'));
        // No tmp leftovers.
        let entries: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(entries.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn atomic_write_json_async_abort_in_flight_does_not_overwrite_newer_publication() {
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!("prts-atomic-abort-{}", uuid_nodash()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("meta.json");
        std::fs::write(&path, r#"{"gen":"initial"}"#).unwrap();

        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();

        let target_path = path.clone();
        let handle = tokio::spawn(async move {
            let staged = stage_atomic_write_json_async_with_hook(
                target_path,
                serde_json::json!({"gen": "stale"}),
                move || {
                    let _ = started_tx.send(());
                    let _ = release_rx.recv_timeout(Duration::from_secs(5));
                    // Signal after the hook returns; the cancellation cleanup
                    // runs immediately on the same blocking worker thread.
                    let _ = done_tx.send(());
                },
            )
            .await?;
            staged.commit()
        });

        // Wait until the blocking worker has actually created and flushed the temp file.
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("staging worker should start");

        // Abort the async task (simulating lease release) while the worker is still in flight.
        handle.abort();
        let _ = handle.await;

        // A newer publisher now publishes its authoritative metadata.
        atomic_write_json(&path, &serde_json::json!({"gen": "newer"})).unwrap();

        // Release the detached worker and wait for it to finish cleaning up.
        let _ = release_tx.send(());
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("detached worker should observe release");
        // Poll briefly until the detached worker deletes its cancelled temp file.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::fs::read_dir(&dir).unwrap().count() > 1 && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        assert_eq!(
            serde_json::from_str::<Value>(&std::fs::read_to_string(&path).unwrap()).unwrap(),
            serde_json::json!({"gen": "newer"}),
            "aborted async write must never rename stale content over newer publication"
        );
        let entries: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(entries.len(), 1, "cancelled temp file must be removed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_respects_keep_cutoff_and_hidden() {
        let dir = std::env::temp_dir().join(format!("prts-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("old")).unwrap();
        std::fs::create_dir_all(dir.join("new")).unwrap();
        std::fs::create_dir_all(dir.join(".staging.tmp")).unwrap();
        std::fs::write(dir.join("old/file.txt"), "x").unwrap();

        let stale = filetime::FileTime::from_unix_time(0, 0);
        filetime::set_file_mtime(dir.join("old"), stale).unwrap();
        filetime::set_file_mtime(dir.join(".staging.tmp"), stale).unwrap();

        let keep = HashSet::from([dir.join("new")]);
        prune_old_trees(&dir, &keep, 24 * 60 * 60 * 1000, true);
        assert!(!dir.join("old").exists());
        assert!(dir.join("new").exists());
        assert!(dir.join(".staging.tmp").exists()); // skipHidden

        prune_old_trees(&dir, &keep, 24 * 60 * 60 * 1000, false);
        assert!(!dir.join(".staging.tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unpublished_dir_guard_cleans_up_even_during_runtime_shutdown() {
        let root = std::env::temp_dir().join(format!("prts-unpub-{}", uuid::Uuid::new_v4()));
        let armed_dir = root.join(".armed.tmp");
        let queued_dir = root.join(".queued-cleanup.tmp");
        std::fs::create_dir_all(&armed_dir).unwrap();
        std::fs::create_dir_all(&queued_dir).unwrap();
        std::fs::write(armed_dir.join("artifact.bin"), b"data").unwrap();
        std::fs::write(queued_dir.join("artifact.bin"), b"data").unwrap();

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        runtime.spawn_blocking(move || {
            let _ = entered_tx.send(());
            let _ = release_rx.recv();
        });
        entered_rx.recv().unwrap();

        let (armed_tx, armed_rx) = std::sync::mpsc::channel();
        let armed_for_task = armed_dir.clone();
        runtime.spawn(async move {
            let _guard = UnpublishedDirGuard::new(Some(armed_for_task));
            let _ = armed_tx.send(());
            std::future::pending::<()>().await;
        });
        armed_rx.recv().unwrap();

        let (queued_tx, queued_rx) = std::sync::mpsc::channel();
        let queued_for_task = queued_dir.clone();
        runtime.spawn(async move {
            let guard = UnpublishedDirGuard::new(Some(queued_for_task));
            let _ = queued_tx.send(());
            guard.cleanup_now().await;
        });
        queued_rx.recv().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));

        // Shut down while the sole blocking thread is still occupied: both the
        // armed guard and the queued `cleanup_now().await` guard must remove
        // their directories synchronously before shutdown returns.
        runtime.shutdown_timeout(std::time::Duration::from_millis(200));
        assert!(
            !armed_dir.exists(),
            "armed staging dir must be removed before runtime shutdown returns"
        );
        assert!(
            !queued_dir.exists(),
            "queued cleanup_now staging dir must be removed before runtime shutdown returns"
        );
        let _ = release_tx.send(());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn unpublished_dir_guard_skips_queued_dir_creation_after_cancellation() {
        let root =
            std::env::temp_dir().join(format!("prts-create-cancel-{}", uuid::Uuid::new_v4()));
        let staged = root.join(".staging.tmp");
        std::fs::create_dir_all(&root).unwrap();

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        runtime.spawn_blocking(move || {
            let _ = entered_tx.send(());
            let _ = release_rx.recv();
        });
        entered_rx.recv().unwrap();

        let (queued_tx, queued_rx) = std::sync::mpsc::channel();
        let staged_for_task = staged.clone();
        let handle = runtime.spawn(async move {
            let guard = UnpublishedDirGuard::new(Some(staged_for_task));
            let _ = queued_tx.send(());
            let _ = guard
                .with_dir_blocking(|dir, _| {
                    std::fs::create_dir_all(dir)?;
                    Ok(())
                })
                .await;
        });
        queued_rx.recv().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        handle.abort();
        std::thread::sleep(std::time::Duration::from_millis(20));
        // Now release the blocking thread so the queued creation task runs and
        // must observe the cancelled guard without creating `staged`.
        let _ = release_tx.send(());
        runtime.shutdown_timeout(std::time::Duration::from_secs(1));
        assert!(
            !staged.exists(),
            "cancelled with_dir_blocking must not recreate staging dir after Drop"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn unpublished_dir_guard_interrupts_running_staging_work_and_cleans_up() {
        let root = std::env::temp_dir().join(format!("prts-run-cancel-{}", uuid::Uuid::new_v4()));
        let staged = root.join(".staging.tmp");
        std::fs::create_dir_all(&root).unwrap();

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .max_blocking_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (saw_cancel_tx, saw_cancel_rx) = std::sync::mpsc::channel();
        let staged_for_task = staged.clone();
        let handle = runtime.spawn(async move {
            let guard = UnpublishedDirGuard::new(Some(staged_for_task));
            let _ = guard
                .with_dir_blocking(move |dir, cancel| {
                    std::fs::create_dir_all(dir)?;
                    std::fs::write(dir.join("partial.bin"), b"part")?;
                    let _ = entered_tx.send(());
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
                    while !cancel.is_cancelled() {
                        if std::time::Instant::now() >= deadline {
                            let _ = saw_cancel_tx.send(false);
                            return Ok(());
                        }
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    let _ = saw_cancel_tx.send(true);
                    Err(SyncError::message("staging cancelled"))
                })
                .await;
        });

        // Wait until the blocking worker has already created files inside `staged`.
        entered_rx.recv().unwrap();
        assert!(staged.exists());
        handle.abort();

        assert!(saw_cancel_rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .expect("running blocking worker must observe cooperative cancellation"));
        runtime.shutdown_timeout(std::time::Duration::from_secs(1));
        assert!(
            !staged.exists(),
            "partial staging dir from interrupted worker must be deleted on Drop"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn unpublished_dir_guard_observes_sync_control_cancel_without_aborting_future() {
        let root = std::env::temp_dir().join(format!("prts-ctl-cancel-{}", uuid::Uuid::new_v4()));
        let staged = root.join(".staging.tmp");
        std::fs::create_dir_all(&root).unwrap();

        let control = super::super::control::Control::background();
        let control_for_task = std::sync::Arc::clone(&control);
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let staged_for_task = staged.clone();

        let task = tokio::spawn(async move {
            control_for_task
                .scope(async move {
                    let guard = UnpublishedDirGuard::new(Some(staged_for_task));
                    let result = guard
                        .with_dir_blocking(move |dir, cancel| {
                            std::fs::create_dir_all(dir)?;
                            std::fs::write(dir.join("partial.bin"), b"part")?;
                            let _ = entered_tx.send(());
                            let deadline =
                                std::time::Instant::now() + std::time::Duration::from_secs(2);
                            while !cancel.is_cancelled() {
                                if std::time::Instant::now() >= deadline {
                                    return Ok(false);
                                }
                                std::thread::sleep(std::time::Duration::from_millis(5));
                            }
                            Ok(true)
                        })
                        .await;
                    guard.cleanup_now().await;
                    result
                })
                .await
        });

        tokio::task::spawn_blocking(move || entered_rx.recv().unwrap())
            .await
            .unwrap();
        // Cancel via Control::cancel without dropping or aborting the future.
        control.cancel(130);
        let observed = tokio::time::timeout(std::time::Duration::from_secs(1), task)
            .await
            .expect("Control::cancel must interrupt running staging copy promptly")
            .unwrap()
            .unwrap();
        assert!(observed, "worker must observe Control::cancel");
        assert!(
            !staged.exists(),
            "staging dir must be cleaned up after Control::cancel"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
