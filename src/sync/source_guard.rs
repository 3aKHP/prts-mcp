//! Directory ownership prevents accidental reuse across GitHub sources.
//! This is a local consistency guard, not an authenticity mechanism.
use super::primitives::atomic_write_json;
use crate::config::{DataBackend, DataSource, RuntimeConfig};
pub use crate::storage::source_guard::verify;
use crate::storage::source_guard::{check_marker, MARKER};
use serde_json::json;
use std::{
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
};

const LOCK: &str = ".prts-data-source.lock";

fn marker_temp(name: &str) -> bool {
    // atomic_write_json always prepends a leading dot to the target basename
    // (`.prts-data-source.json` -> `..prts-data-source.json.<uuidv4>.tmp`).
    name.strip_prefix('.')
        .and_then(|rest| rest.strip_prefix(MARKER))
        .and_then(|suffix| suffix.strip_prefix('.')?.strip_suffix(".tmp"))
        .is_some_and(|id| {
            // Only the lowercase, unhyphenated UUIDv4s used by atomic_write_json.
            let bytes = id.as_bytes();
            bytes.len() == 32
                && bytes[12] == b'4'
                && matches!(bytes[16], b'8' | b'9' | b'a' | b'b')
                && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
}

/// Bind empty custom-source directories; never adopt existing unmarked data.
/// Default-source legacy volumes remain byte-for-byte unchanged.
pub fn ensure(root: &Path, source: &DataSource) -> Result<(), String> {
    super::control::checkpoint()?;
    let result = (|| {
        if source.is_default() {
            check_marker(root, source)?;
            return Ok(());
        }
        fs::create_dir_all(root).map_err(|e| e.to_string())?;
        // Keep the lock inode: unlinking it would allow two independent locks.
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join(LOCK))
            .map_err(|e| e.to_string())?;
        super::control::lock_source(&lock)?;
        if check_marker(root, source)? {
            return Ok(());
        }
        let mut stale_markers = Vec::new();
        for entry in fs::read_dir(root).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry.file_name();
            if name == LOCK {
                continue;
            }
            if name.to_str().is_some_and(marker_temp)
                && entry.file_type().map_err(|e| e.to_string())?.is_file()
            {
                stale_markers.push(entry.path());
                continue;
            }
            return Err(
                "custom source requires an empty directory or a matching source marker".into(),
            );
        }
        // Never delete files in a directory we refused to adopt; fail adoption
        // if a recognized stale temp marker cannot be removed.
        for path in stale_markers {
            if let Err(err) = fs::remove_file(&path) {
                if err.kind() != std::io::ErrorKind::NotFound {
                    return Err(format!("failed to remove stale source marker: {err}"));
                }
            }
        }
        atomic_write_json(
            &root.join(MARKER),
            &json!({"schemaVersion": 1, "repo": source.slug()}),
        )
        .map_err(|e| e.to_string())
    })();
    result.map_err(|error| {
        format!(
            "{}: {error}; use a separate data directory for {}",
            root.display(),
            source.slug()
        )
    })
}

/// Scoped administrative callers must not block the async signal driver while
/// acquiring the ownership lock. The same guard and wait budget run in a worker.
pub async fn ensure_async(root: &Path, source: &DataSource) -> Result<(), String> {
    if let Some(control) = super::control::current() {
        let root = root.to_owned();
        let source = source.clone();
        tokio::task::spawn_blocking(move || control.blocking_scope(|| ensure(&root, &source)))
            .await
            .map_err(|error| error.to_string())?
    } else {
        ensure(root, source)
    }
}

fn data_roots(config: &RuntimeConfig) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    match config.data_backend {
        DataBackend::Json => {
            if !config.is_custom_gamedata {
                roots.extend([config.gamedata_path.clone(), config.levels_path.clone()]);
            }
            if config.story_sync_enabled {
                roots.push(
                    config
                        .storyjson_zip
                        .parent()
                        .unwrap_or(Path::new("."))
                        .into(),
                );
            }
        }
        DataBackend::Sqlite if config.custom_database.is_none() => {
            roots.push(config.database_dir.clone())
        }
        DataBackend::Sqlite => (),
    }
    roots.sort();
    roots.dedup();
    roots
}

pub fn sync_roots(config: &RuntimeConfig) -> Vec<PathBuf> {
    let mut roots = data_roots(config);
    if config.images_enabled && config.local_image {
        roots.push(config.images_path.clone());
    }
    roots.sort();
    roots.dedup();
    roots
}

pub fn verify_data(config: &RuntimeConfig) -> Result<(), String> {
    for root in data_roots(config) {
        verify(&root, &config.data_source)?;
    }
    Ok(())
}

/// Run before initializing readers, and again before scheduled writes.
pub fn prepare(config: &RuntimeConfig) -> Result<(), String> {
    for root in sync_roots(config) {
        ensure(&root, &config.data_source)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("prts-source-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn recovers_from_interrupted_marker_write_only_in_empty_directory() {
        let dir = Temp::new();
        let root = dir.path();
        let source = DataSource::parse(Some("a/data")).unwrap();
        let temps = [0, 1].map(|_| {
            let id = uuid::Uuid::new_v4().simple();
            let path = root.join(format!(".{MARKER}.{id}.tmp"));
            fs::write(&path, b"{").unwrap();
            path
        });
        let other = root.join("other.tmp");
        fs::write(&other, b"data").unwrap();
        assert!(ensure(root, &source).is_err());
        fs::remove_file(other).unwrap();
        let subdir = root.join(format!(".{MARKER}.{}.tmp", uuid::Uuid::new_v4().simple()));
        fs::create_dir(&subdir).unwrap();
        assert!(ensure(root, &source).is_err());
        fs::remove_dir(subdir).unwrap();
        fs::write(root.join(MARKER), b"{").unwrap();
        assert!(ensure(root, &source).is_err());
        fs::remove_file(root.join(MARKER)).unwrap();
        assert!(temps.iter().all(|path| path.is_file()));
        ensure(root, &source).unwrap();
        verify(root, &source).unwrap();
        assert!(temps.iter().all(|path| !path.exists()));
        assert!(root.join(LOCK).is_file());
        assert_eq!(fs::read_dir(root).unwrap().count(), 2);
    }

    #[test]
    fn non_v4_marker_temps_block_adoption_and_are_preserved() {
        let dir = Temp::new();
        let root = dir.path();
        let source = DataSource::parse(Some("a/data")).unwrap();
        for name in [
            "..prts-data-source.json.00000000000000000000000000000000.tmp",
            "..prts-data-source.json.00000000000010008000000000000000.tmp",
            "..prts-data-source.json.0000000000004000c000000000000000.tmp",
            ".prts-data-source.json.00000000000040008000000000000000.tmp",
            ".prts-data-source.json.0000000000004000A000000000000000.tmp",
        ] {
            let path = root.join(name);
            fs::write(&path, b"keep").unwrap();
            assert!(ensure(root, &source).is_err(), "{name}");
            assert!(!root.join(MARKER).exists());
            assert_eq!(fs::read(&path).unwrap(), b"keep");
            fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn marker_lookalikes_prevent_unmarked_directory_adoption() {
        let dir = Temp::new();
        let root = dir.path();
        let source = DataSource::parse(Some("a/data")).unwrap();
        for id in [
            "backup".to_owned(),
            "a".repeat(31),
            "a".repeat(33),
            "A".repeat(32),
            "g".repeat(32),
        ] {
            for prefix in ["", "."] {
                let file = root.join(format!("{prefix}{MARKER}.{id}.tmp"));
                fs::write(&file, b"backup").unwrap();
                assert!(ensure(root, &source).is_err());
                assert!(!root.join(MARKER).exists());
                assert_eq!(fs::read(&file).unwrap(), b"backup");
                fs::remove_file(file).unwrap();
            }
        }
    }

    #[test]
    fn rejects_legacy_and_other_sources_without_modifying_data() {
        let dir = Temp::new();
        let root = dir.path();
        let a = DataSource::parse(Some("a/data")).unwrap();
        fs::write(root.join("old.zip"), b"old").unwrap();
        assert!(ensure(root, &a).is_err());
        assert_eq!(fs::read(root.join("old.zip")).unwrap(), b"old");
        fs::remove_file(root.join("old.zip")).unwrap();
        ensure(root, &a).unwrap();
        fs::write(root.join("new.zip"), b"new").unwrap();
        ensure(root, &a).unwrap();
        assert!(ensure(root, &DataSource::parse(Some("b/data")).unwrap()).is_err());
        assert!(ensure(root, &DataSource::default()).is_err());
        fs::write(root.join(MARKER), b"broken").unwrap();
        assert!(ensure(root, &a).is_err());
    }
    #[test]
    fn default_source_does_not_create_files() {
        let dir = Temp::new();
        ensure(dir.path(), &DataSource::default()).unwrap();
        verify(dir.path(), &DataSource::default()).unwrap();
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        ensure(&dir.path().join("absent"), &DataSource::default()).unwrap();
        assert!(!dir.path().join("absent").exists());
        fs::write(dir.path().join("legacy.zip"), b"legacy").unwrap();
        verify(dir.path(), &DataSource::default()).unwrap();
    }
    #[test]
    fn concurrent_binding_has_one_owner() {
        let dir = Temp::new();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let threads: Vec<_> = ["a/data", "b/data"]
            .into_iter()
            .map(|slug| {
                let root = dir.path().to_owned();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    ensure(&root, &DataSource::parse(Some(slug)).unwrap()).is_ok()
                })
            })
            .collect();
        assert_eq!(
            threads
                .into_iter()
                .map(|t| usize::from(t.join().unwrap()))
                .sum::<usize>(),
            1
        );
    }
}
