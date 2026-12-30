//! JSON store abstraction — port of the TS stores.ts read path.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::Value;
use zip::ZipArchive;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("Unsafe dataset path: {0}")]
    UnsafePath(String),
    #[error("Dataset file not found: {0}")]
    NotFound(String),
    #[error("Dataset zip entry not found: {0}")]
    ZipEntryNotFound(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("JSON parse failure in {path}: {message}")]
    BadJson { path: String, message: String },
}

impl StoreError {
    /// True when the error indicates a permanently absent, unsafe-path, or
    /// malformed/corrupt archive or blob entry (missing file/entry, bad JSON,
    /// unsupported zip compression, corrupt/truncated compressed stream, bad
    /// CRC, or decompressed entry exceeding the safety limit) rather than a
    /// transient storage I/O error.
    pub(crate) fn is_permanent_entry_error(&self) -> bool {
        match self {
            Self::UnsafePath(_)
            | Self::NotFound(_)
            | Self::ZipEntryNotFound(_)
            | Self::BadJson { .. } => true,
            Self::Io(io_err) => {
                is_filesystem_loop(io_err)
                    || matches!(
                        io_err.kind(),
                        std::io::ErrorKind::InvalidData
                            | std::io::ErrorKind::InvalidInput
                            | std::io::ErrorKind::InvalidFilename
                            | std::io::ErrorKind::NotADirectory
                            | std::io::ErrorKind::IsADirectory
                            | std::io::ErrorKind::UnexpectedEof
                    )
            }
        }
    }
}

fn is_filesystem_loop(io_err: &std::io::Error) -> bool {
    #[cfg(target_os = "linux")]
    {
        io_err.raw_os_error() == Some(40)
    }
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    {
        io_err.raw_os_error() == Some(62)
    }
    #[cfg(windows)]
    {
        // ERROR_CANT_RESOLVE_FILENAME (1921) for cyclic symlinks / junctions.
        io_err.raw_os_error() == Some(1921)
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        windows
    )))]
    {
        let _ = io_err;
        false
    }
}

pub trait JsonStore: Send + Sync {
    /// TS `exists()` throws on unsafe paths, so this is fallible too; callers
    /// that only feed fixed dataset paths simply unwrap-or-propagate.
    fn exists(&self, path: &str) -> Result<bool, StoreError>;
    fn read_json(&self, path: &str) -> Result<Value, StoreError>;
}

/// normalizePath(): backslashes fold to '/', absolute paths and any `..`
/// segment are rejected, empty and `.` segments drop out.
fn normalize_path(path: &str) -> Result<String, StoreError> {
    let normalized = path.replace('\\', "/");
    if normalized.starts_with('/') {
        return Err(StoreError::UnsafePath(path.to_string()));
    }
    let mut parts = Vec::new();
    for part in normalized.split('/') {
        match part {
            "" | "." => {}
            ".." => return Err(StoreError::UnsafePath(path.to_string())),
            p => parts.push(p.to_string()),
        }
    }
    Ok(parts.join("/"))
}

/// Upper bound for a single decompressed JSON entry read from a ZIP archive.
/// Generously exceeds the full unpacked gamedata excel table set (~104 MB)
/// while bounding memory against malformed archives or ZIP bombs.
pub(crate) const MAX_ZIP_ENTRY_BYTES: u64 = 128 * 1024 * 1024;

/// Count actual decoder output even when the archive understates its size.
pub(super) fn copy_bounded(
    reader: impl Read,
    output: &mut impl std::io::Write,
    limit: u64,
) -> std::io::Result<()> {
    let bytes = std::io::copy(&mut reader.take(limit + 1), output)?;
    if bytes > limit {
        return Err(entry_too_large(limit));
    }
    Ok(())
}

fn entry_too_large(limit: u64) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        format!("Decompressed entry exceeds {limit}-byte limit"),
    )
}

fn normalize_zip_member_name(name: &str) -> Result<String, StoreError> {
    if name.contains('\0') {
        return Err(StoreError::UnsafePath(name.to_string()));
    }
    let normalized = name.replace('\\', "/");
    if normalized.is_empty() || normalized.starts_with('/') {
        return Err(StoreError::UnsafePath(name.to_string()));
    }
    let mut parts = Vec::new();
    for part in normalized.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err(StoreError::UnsafePath(name.to_string()));
        }
        parts.push(part);
    }
    Ok(parts.join("/"))
}

fn normalize_zip_prefix(prefix: &str) -> String {
    let trimmed = prefix.replace('\\', "/");
    let trimmed = trimmed.trim_matches('/');
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("{trimmed}/")
    }
}

fn zip_entry_key(prefix: &str, normalized_rel: &str) -> String {
    if prefix.is_empty() {
        normalized_rel.to_string()
    } else if normalized_rel.is_empty() {
        prefix.to_string()
    } else {
        format!("{prefix}{normalized_rel}")
    }
}

/// Shared read-only ZIP archive backend cached at generation (`DataView`) scope.
///
/// The central directory is parsed once on `open()` into an immutable entry-index
/// map so `exists()` / `has_all()` are lock-free O(1) lookups and repeated
/// `DirectoryStore` handles share a single opened archive without reparsing the
/// central directory or writing any sidecar/temp files.
pub struct ZipDirectoryBackend {
    path: PathBuf,
    entries: HashMap<String, usize>,
    archive: Mutex<ZipArchive<std::fs::File>>,
}

impl ZipDirectoryBackend {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let path = path.into();
        let file = std::fs::File::open(&path).map_err(StoreError::Io)?;
        let mut archive = ZipArchive::new(file)
            .map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))?;
        if !archive.is_empty() {
            // Probe index 0 with header consistency enabled so `zip`'s own
            // `has_duplicate_names` flag rejects raw exact duplicate central
            // directory entries before IndexMap deduplication hides them.
            archive
                .by_index_with_options(
                    0,
                    zip::read::ZipReadOptions::new().enforce_header_consistency(true),
                )
                .map_err(|e| {
                    StoreError::Io(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        e.to_string(),
                    ))
                })?;
        }
        let mut entries = HashMap::with_capacity(archive.len());
        for index in 0..archive.len() {
            let entry = archive
                .by_index_data(index)
                .map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))?;
            if entry.is_dir() {
                continue;
            }
            let name = entry
                .name()
                .map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))?;
            let normalized = normalize_zip_member_name(&name)?;
            if entries.insert(normalized, index).is_some() {
                return Err(StoreError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("Duplicate ZIP entry: {name}"),
                )));
            }
        }
        Ok(Self {
            path,
            entries,
            archive: Mutex::new(archive),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn exists(&self, entry_name: &str) -> bool {
        self.entries.contains_key(entry_name)
    }

    pub fn has_all(&self, required: &[&str]) -> bool {
        required.iter().all(|name| self.entries.contains_key(*name))
    }

    pub fn read_to_string(
        &self,
        entry_name: &str,
        display_path: &str,
    ) -> Result<String, StoreError> {
        self.read_to_string_with_limit(entry_name, display_path, MAX_ZIP_ENTRY_BYTES)
    }

    fn read_to_string_with_limit(
        &self,
        entry_name: &str,
        display_path: &str,
        max_bytes: u64,
    ) -> Result<String, StoreError> {
        let &index = self
            .entries
            .get(entry_name)
            .ok_or_else(|| StoreError::NotFound(display_path.to_string()))?;
        let mut bytes = Vec::new();
        {
            let mut archive = self.archive.lock().map_err(|_| {
                StoreError::Io(std::io::Error::other("ZipDirectoryBackend lock poisoned"))
            })?;
            crate::text::cancellation::check().map_err(|e| {
                StoreError::Io(std::io::Error::new(std::io::ErrorKind::Interrupted, e))
            })?;
            let entry = archive
                .by_index_with_options(
                    index,
                    zip::read::ZipReadOptions::new().enforce_header_consistency(true),
                )
                .map_err(|e| match e {
                    zip::result::ZipError::FileNotFound => {
                        StoreError::ZipEntryNotFound(display_path.to_string())
                    }
                    zip::result::ZipError::Io(err) => StoreError::Io(err),
                    other => StoreError::Io(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        other.to_string(),
                    )),
                })?;
            bytes.reserve(entry.size().min(max_bytes).min(16 * 1024 * 1024) as usize);
            let mut limited = entry.take(max_bytes.saturating_add(1));
            limited.read_to_end(&mut bytes).map_err(StoreError::Io)?;
        }
        if bytes.len() as u64 > max_bytes {
            return Err(StoreError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("Dataset zip entry exceeds {max_bytes}-byte limit: {display_path}"),
            )));
        }
        String::from_utf8(bytes).map_err(|e| StoreError::BadJson {
            path: display_path.to_string(),
            message: e.to_string(),
        })
    }
}

enum DirectoryBackend {
    Fs,
    Database {
        database: Arc<super::sqlite::GameDb>,
        namespace: &'static str,
    },
    Zip {
        archive: Arc<ZipDirectoryBackend>,
        prefix: String,
    },
}

pub struct DirectoryStore {
    root: PathBuf,
    backend: DirectoryBackend,
}

impl DirectoryStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            backend: DirectoryBackend::Fs,
        }
    }

    pub fn database(
        root: PathBuf,
        database: Arc<super::sqlite::GameDb>,
        namespace: &'static str,
    ) -> Self {
        Self {
            root,
            backend: DirectoryBackend::Database {
                database,
                namespace,
            },
        }
    }

    pub fn from_zip_backend(
        root: PathBuf,
        archive: Arc<ZipDirectoryBackend>,
        prefix: &str,
    ) -> Self {
        Self {
            root,
            backend: DirectoryBackend::Zip {
                archive,
                prefix: normalize_zip_prefix(prefix),
            },
        }
    }

    pub fn zip_archive(path: impl Into<PathBuf>, prefix: &str) -> Result<Self, StoreError> {
        let path = path.into();
        let archive = Arc::new(ZipDirectoryBackend::open(&path)?);
        Ok(Self::from_zip_backend(path, archive, prefix))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn read_text(&self, path: &str) -> Result<String, StoreError> {
        match &self.backend {
            DirectoryBackend::Fs => {
                let target = self.resolve(path)?;
                let bytes = std::fs::read(&target).map_err(|e| match e.kind() {
                    std::io::ErrorKind::NotFound => StoreError::NotFound(path.to_string()),
                    _ => StoreError::Io(e),
                })?;
                String::from_utf8(bytes).map_err(|e| StoreError::BadJson {
                    path: path.to_string(),
                    message: e.to_string(),
                })
            }
            DirectoryBackend::Database {
                database,
                namespace,
            } => {
                let normalized = normalize_path(path)?;
                let bytes = match database.raw_optional(namespace, &normalized) {
                    Ok(Some(bytes)) => bytes,
                    Ok(None) => return Err(StoreError::NotFound(path.to_string())),
                    Err(super::sqlite::RawBlobError::CorruptBlob(io_err)) => {
                        return Err(StoreError::Io(io_err));
                    }
                    Err(super::sqlite::RawBlobError::Storage(e)) => {
                        return Err(StoreError::Io(std::io::Error::other(e)));
                    }
                };
                String::from_utf8(bytes).map_err(|e| StoreError::BadJson {
                    path: path.to_string(),
                    message: e.to_string(),
                })
            }
            DirectoryBackend::Zip { archive, prefix } => {
                let normalized = normalize_path(path)?;
                let key = zip_entry_key(prefix, &normalized);
                archive.read_to_string(&key, path)
            }
        }
    }

    /// Deserialize domain-owned data without first retaining a complete Value tree.
    pub(crate) fn read_json_as<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
    ) -> Result<T, StoreError> {
        let text = self.read_text(path)?;
        serde_json::from_str(&text).map_err(|e| StoreError::BadJson {
            path: path.to_string(),
            message: e.to_string(),
        })
    }

    /// Retain a domain's consumed fields while validating the complete JSON.
    pub(crate) fn read_json_projected(
        &self,
        path: &str,
        projection: super::projection::Projection,
    ) -> Result<Value, StoreError> {
        let text = self.read_text(path)?;
        super::projection::from_str(&text, projection).map_err(|e| StoreError::BadJson {
            path: path.to_string(),
            message: e.to_string(),
        })
    }

    /// Parse directly into an immutable cache representation.
    pub(crate) fn read_json_frozen(
        &self,
        path: &str,
        projection: super::projection::Projection,
    ) -> Result<super::frozen::FrozenValue, StoreError> {
        let text = self.read_text(path)?;
        super::frozen::from_str(&text, projection).map_err(|e| StoreError::BadJson {
            path: path.to_string(),
            message: e.to_string(),
        })
    }

    /// Resolve a dataset path (TS `resolvePath`): normalize, join under the
    /// root, reject escapes. Public because diagnostics messages print the
    /// same absolute path the oracle's resolveForDiagnostics shows.
    pub fn resolve(&self, path: &str) -> Result<PathBuf, StoreError> {
        let normalized = normalize_path(path)?;
        // The normalized form contains no absolute or parent segments, so
        // joining cannot escape the root; the component walk makes that
        // explicit instead of relying on lexical string checks.
        let mut target = self.root.clone();
        for part in normalized.split('/') {
            target.push(part);
        }
        match target.components().next_back() {
            Some(Component::ParentDir) | Some(Component::RootDir) => {
                Err(StoreError::UnsafePath(path.to_string()))
            }
            _ => Ok(target),
        }
    }
}

impl JsonStore for DirectoryStore {
    fn exists(&self, path: &str) -> Result<bool, StoreError> {
        match &self.backend {
            DirectoryBackend::Fs => {
                // Unsafe paths propagate (TS throws); distinguish confirmed
                // absence (`NotFound` / `NotADirectory`) from transient I/O errors.
                let full = self.resolve(path)?;
                match std::fs::metadata(&full) {
                    Ok(meta) => Ok(meta.is_file()),
                    Err(err)
                        if matches!(
                            err.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                        ) =>
                    {
                        Ok(false)
                    }
                    Err(err) => Err(StoreError::Io(err)),
                }
            }
            DirectoryBackend::Database {
                database,
                namespace,
            } => {
                let normalized = normalize_path(path)?;
                database
                    .exists(namespace, &normalized)
                    .map_err(|e| StoreError::Io(std::io::Error::other(e)))
            }
            DirectoryBackend::Zip { archive, prefix } => {
                let normalized = normalize_path(path)?;
                let key = zip_entry_key(prefix, &normalized);
                Ok(archive.exists(&key))
            }
        }
    }

    fn read_json(&self, path: &str) -> Result<Value, StoreError> {
        let text = self.read_text(path)?;
        serde_json::from_str(&text).map_err(|e| StoreError::BadJson {
            path: path.to_string(),
            message: e.to_string(),
        })
    }
}

enum ZipHandle {
    Unopened,
    File(std::fs::File, Option<String>),
    Archive(ZipArchive<std::fs::File>, Option<String>),
}

type ZipCache = Mutex<ZipHandle>;

pub struct ZipStore {
    zip_path: PathBuf,
    database: Option<Arc<super::sqlite::GameDb>>,
    opened_database: Mutex<Option<Arc<super::sqlite::GameDb>>>,
    // Mirrors the TS lazy `_zip: AdmZip | null` — opened on first use and
    // dropped by close(). ZipArchive keeps a file handle, not the archive in
    // memory: entries are read from disk per request.
    cache: ZipCache,
}

impl ZipStore {
    pub(crate) fn check_entry_size(size: u64) -> std::io::Result<()> {
        if size > MAX_ZIP_ENTRY_BYTES {
            return Err(entry_too_large(MAX_ZIP_ENTRY_BYTES));
        }
        Ok(())
    }

    pub(crate) fn copy_entry(
        entry: zip::read::ZipFile<'_, std::fs::File>,
        output: &mut impl std::io::Write,
    ) -> std::io::Result<()> {
        Self::check_entry_size(entry.size())?;
        copy_bounded(entry, output, MAX_ZIP_ENTRY_BYTES)
    }

    pub(crate) fn uses_database(&self) -> bool {
        if self.database.is_some()
            || self
                .opened_database
                .lock()
                .expect("ZipStore db lock")
                .is_some()
        {
            return true;
        }
        if !matches!(
            *self.cache.lock().expect("ZipStore lock"),
            ZipHandle::Unopened
        ) {
            return false;
        }
        super::sqlite::is_database(&self.zip_path)
    }

    /// SQLite metadata belongs to its admitted generation. ZIP behavior remains
    /// uncached; failed loads and over-budget objects are retried by callers.
    pub(crate) fn cached_object(
        &self,
        key: &'static str,
        load: impl FnOnce() -> Result<serde_json::Map<String, Value>, String>,
    ) -> Result<std::sync::Arc<serde_json::Map<String, Value>>, String> {
        if let Some(db) = self.database_handle()? {
            return db.objects.get_or_load(key, load);
        }
        load().map(std::sync::Arc::new)
    }

    pub fn new(zip_path: impl Into<PathBuf>) -> Self {
        Self {
            zip_path: zip_path.into(),
            database: None,
            opened_database: Mutex::new(None),
            cache: Mutex::new(ZipHandle::Unopened),
        }
    }

    pub(crate) fn from_database(db: Arc<super::sqlite::GameDb>) -> Self {
        Self {
            zip_path: db.path.clone(),
            database: Some(db),
            opened_database: Mutex::new(None),
            cache: Mutex::new(ZipHandle::Unopened),
        }
    }

    pub(crate) fn database_handle(&self) -> Result<Option<Arc<super::sqlite::GameDb>>, String> {
        if let Some(db) = &self.database {
            return Ok(Some(Arc::clone(db)));
        }
        let mut opened = self.opened_database.lock().expect("ZipStore db lock");
        if let Some(db) = opened.as_ref() {
            return Ok(Some(Arc::clone(db)));
        }
        if !matches!(
            *self.cache.lock().expect("ZipStore lock"),
            ZipHandle::Unopened
        ) {
            return Ok(None);
        }
        if super::sqlite::is_database(&self.zip_path) {
            let db = super::sqlite::GameDb::open(&self.zip_path)?;
            *opened = Some(Arc::clone(&db));
            return Ok(Some(db));
        }
        Ok(None)
    }

    pub fn zip_path(&self) -> &Path {
        &self.zip_path
    }

    /// Identity token of the actual opened ZIP file handle (or admitted SQLite
    /// `GameDb`), without parsing the ZIP central directory until an archive
    /// read actually occurs.
    pub(crate) fn opened_identity(&self) -> Result<Option<String>, String> {
        if let Some(db) = self.database_handle()? {
            return Ok(Some(format!("db:{}:{}", db.path.display(), db.identity)));
        }
        let mut guard = self.cache.lock().expect("ZipStore lock");
        if matches!(*guard, ZipHandle::Unopened) {
            let file = std::fs::File::open(&self.zip_path).map_err(|e| e.to_string())?;
            let token = super::identity::file_token(&file)
                .map(|token| format!("zip:{}:{token}", self.zip_path.display()));
            *guard = ZipHandle::File(file, token);
        }
        match &*guard {
            ZipHandle::File(_, token) | ZipHandle::Archive(_, token) => Ok(token.clone()),
            ZipHandle::Unopened => unreachable!(),
        }
    }

    /// True when this pinned archive or lazily opened SQLite file has been
    /// replaced at `zip_path` by a different file identity on disk.
    pub(crate) fn is_superseded(&self) -> bool {
        if self.database.is_some() {
            return false;
        }
        let Ok(Some(opened)) = self.opened_identity() else {
            return false;
        };
        let Some(current_token) = super::identity::path_token(&self.zip_path) else {
            return false;
        };
        let prefix = if opened.starts_with("db:") {
            "db"
        } else {
            "zip"
        };
        opened != format!("{prefix}:{}:{current_token}", self.zip_path.display())
    }

    fn with_archive<T>(
        &self,
        run: impl FnOnce(&mut ZipArchive<std::fs::File>) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let mut guard = self.cache.lock().expect("ZipStore lock");
        crate::text::cancellation::check()
            .map_err(|e| StoreError::Io(std::io::Error::new(std::io::ErrorKind::Interrupted, e)))?;
        match std::mem::replace(&mut *guard, ZipHandle::Unopened) {
            ZipHandle::Archive(mut archive, token) => {
                let result = run(&mut archive);
                *guard = ZipHandle::Archive(archive, token);
                result
            }
            ZipHandle::File(file, token) => {
                let mut archive = ZipArchive::new(file)
                    .map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))?;
                let result = run(&mut archive);
                *guard = ZipHandle::Archive(archive, token);
                result
            }
            ZipHandle::Unopened => {
                let file = std::fs::File::open(&self.zip_path).map_err(StoreError::Io)?;
                let token = super::identity::file_token(&file)
                    .map(|token| format!("zip:{}:{token}", self.zip_path.display()));
                let mut archive = ZipArchive::new(file)
                    .map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))?;
                let result = run(&mut archive);
                *guard = ZipHandle::Archive(archive, token);
                result
            }
        }
    }

    /// TS `close()` drops the cached archive and any lazily opened database
    /// handle (resource release only; explicitly pinned `from_database`
    /// snapshots remain intact).
    pub fn close(&self) {
        *self.cache.lock().expect("ZipStore lock") = ZipHandle::Unopened;
        *self.opened_database.lock().expect("ZipStore db lock") = None;
    }
}

impl JsonStore for ZipStore {
    fn exists(&self, path: &str) -> Result<bool, StoreError> {
        let inner = normalize_path(path)?;
        if let Some(db) = self
            .database_handle()
            .map_err(|e| StoreError::Io(std::io::Error::other(e)))?
        {
            return db
                .exists("story", &inner)
                .map_err(|e| StoreError::Io(std::io::Error::other(e)));
        }
        let pinned_zip = !matches!(
            *self.cache.lock().expect("ZipStore lock"),
            ZipHandle::Unopened
        );
        if !pinned_zip && !self.zip_path.is_file() {
            return Ok(false);
        }
        self.with_archive(|archive| match archive.by_name(&inner) {
            Ok(_) => Ok(true),
            Err(zip::result::ZipError::FileNotFound) => Ok(false),
            Err(zip::result::ZipError::Io(err)) => Err(StoreError::Io(err)),
            Err(other) => Err(StoreError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                other.to_string(),
            ))),
        })
    }

    fn read_json(&self, path: &str) -> Result<Value, StoreError> {
        let inner = normalize_path(path)?;
        if let Some(db) = self
            .database_handle()
            .map_err(|e| StoreError::Io(std::io::Error::other(e)))?
        {
            let bytes = match db.raw_optional("story", &inner) {
                Ok(Some(bytes)) => bytes,
                Ok(None) => return Err(StoreError::ZipEntryNotFound(path.to_string())),
                Err(super::sqlite::RawBlobError::CorruptBlob(io_err)) => {
                    return Err(StoreError::Io(io_err));
                }
                Err(super::sqlite::RawBlobError::Storage(e)) => {
                    return Err(StoreError::Io(std::io::Error::other(e)));
                }
            };
            return serde_json::from_slice(&bytes).map_err(|e| StoreError::BadJson {
                path: path.into(),
                message: e.to_string(),
            });
        }
        let bytes = self.with_archive(|archive| {
            let entry = archive.by_name(&inner).map_err(|e| match e {
                zip::result::ZipError::FileNotFound => {
                    StoreError::ZipEntryNotFound(path.to_string())
                }
                zip::result::ZipError::Io(err) => StoreError::Io(err),
                other => StoreError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    other.to_string(),
                )),
            })?;
            let mut bytes = Vec::new();
            Self::copy_entry(entry, &mut bytes)?;
            Ok(bytes)
        })?;
        // Only ZIP access needs serialization. Independent chapter JSON can
        // parse concurrently without retaining the archive mutex.
        serde_json::from_slice(&bytes).map_err(|e| StoreError::BadJson {
            path: path.to_string(),
            message: e.to_string(),
        })
    }
}

/// Zip builder used by tests and fixtures (mirrors AdmZip addFile/writeZip).
pub fn write_zip_entries(zip_path: &Path, entries: &[(&str, &[u8])]) -> std::io::Result<()> {
    if let Some(parent) = zip_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = std::fs::File::create(zip_path)?;
    let mut zip = zip::ZipWriter::new(file);
    let options: zip::write::SimpleFileOptions = zip::write::FileOptions::default();
    for (name, bytes) in entries {
        zip.start_file(*name, options)?;
        std::io::Write::write_all(&mut zip, bytes)?;
    }
    zip.finish()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rejects_unsafe_paths() {
        let store = DirectoryStore::new("/tmp/whatever");
        assert!(store.read_json("../escape.json").is_err());
        assert!(store.read_json("/abs.json").is_err());
        assert!(store.read_json("a/../../b.json").is_err());
        assert!(store.read_json("ok/path.json").is_err()); // not found, not unsafe
                                                           // TS exists() also throws on unsafe paths — the error, not false.
        assert!(matches!(
            store.exists("../escape.json"),
            Err(StoreError::UnsafePath(_))
        ));
    }

    #[test]
    fn filesystem_loop_os_error_is_classified_as_permanent() {
        #[cfg(target_os = "linux")]
        let code = 40;
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        ))]
        let code = 62;
        #[cfg(windows)]
        let code = 1921;
        #[cfg(any(
            target_os = "linux",
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly",
            windows
        ))]
        assert!(StoreError::Io(std::io::Error::from_raw_os_error(code)).is_permanent_entry_error());
    }

    #[test]
    fn reads_json_within_root() {
        let dir = std::env::temp_dir().join(format!("prts-store-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("zh_CN/gamedata/excel")).unwrap();
        std::fs::write(
            dir.join("zh_CN/gamedata/excel/stage_table.json"),
            r#"{"stages": {"s1": {"name": "x"}}}"#,
        )
        .unwrap();
        let store = DirectoryStore::new(&dir);
        let v = store
            .read_json("zh_CN/gamedata/excel/stage_table.json")
            .unwrap();
        assert_eq!(v["stages"]["s1"]["name"], "x");
        let backslash = store
            .read_json("zh_CN\\gamedata\\excel\\stage_table.json")
            .unwrap();
        assert_eq!(backslash, v);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bad_json_reports_path() {
        let dir = std::env::temp_dir().join(format!("prts-store-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("bad.json"), "{oops").unwrap();
        let store = DirectoryStore::new(&dir);
        let err = store.read_json("bad.json").unwrap_err();
        assert!(err.to_string().contains("JSON parse failure"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sentinel_read_matches_fixture_shape() {
        let root = std::path::Path::new(".runtime/fixtures/minimal-gamedata-v1");
        if !root.exists() {
            return; // fixture not built in this checkout
        }
        let store = DirectoryStore::new(root);
        let v = store
            .read_json("zh_CN/gamedata/excel/stage_table.json")
            .expect("fixture stage table readable");
        assert!(v["stages"]["main_00-01"]["stageId"].is_string());
        assert_eq!(v["stages"].as_object().map(|m| m.len()), Some(4));
        let _ = json!(null); // keep serde_json::json in scope for parity helpers
    }

    fn zip_fixture(name: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("prts-zip-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let zip_path = dir.join("fixture.zip");
        write_zip_entries(
            &zip_path,
            &[(
                "zh_CN/gamedata/excel/sample.json",
                r#"{"name":"阿米娅","rarity":5}"#.as_bytes(),
            )],
        )
        .unwrap();
        (dir, zip_path)
    }

    #[test]
    fn zip_store_reads_entries_and_reports_missing() {
        let (dir, zip_path) = zip_fixture("read");
        let store = ZipStore::new(&zip_path);
        let fixture = "zh_CN/gamedata/excel/sample.json";
        assert!(store.exists(fixture).unwrap());
        let v = store.read_json(fixture).unwrap();
        assert_eq!(v["name"], "阿米娅");
        assert!(!store.exists("zh_CN/missing.json").unwrap());
        assert!(matches!(
            store.read_json("zh_CN/missing.json"),
            Err(StoreError::ZipEntryNotFound(_))
        ));
        assert!(matches!(
            store.exists("../outside.json"),
            Err(StoreError::UnsafePath(_))
        ));
        assert!(matches!(
            store.exists("/zh_CN/gamedata/excel/sample.json"),
            Err(StoreError::UnsafePath(_))
        ));
        store.close();
        // Still readable after close (re-open), matching the TS lazily reopened path.
        assert!(store.exists(fixture).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn zip_store_missing_archive_exists_false() {
        let store = ZipStore::new("/tmp/definitely-not-here-9x.zip");
        assert!(!store.exists("a.json").unwrap());
        assert!(store.read_json("a.json").is_err());
    }

    #[test]
    fn directory_store_zip_backend_supports_all_five_methods_and_prefixes() {
        use crate::storage::projection::Projection;

        #[derive(serde::Deserialize, Debug, PartialEq)]
        struct Entry {
            name: String,
            rarity: u32,
        }

        let dir = std::env::temp_dir().join(format!("prts-dirzip-{}", uuid::Uuid::new_v4()));
        let zip_path = dir.join("excel.zip");
        write_zip_entries(
            &zip_path,
            &[
                (
                    "zh_CN/gamedata/excel/sample.json",
                    r#"{"name":"阿米娅","rarity":5,"extra":"drop"}"#.as_bytes(),
                ),
                ("zh_CN/gamedata/excel/broken.json", b"{bad"),
                ("root_only.json", br#"{"ok":true}"#),
                ("custom/sub/item.json", br#"{"id":"i1"}"#),
            ],
        )
        .unwrap();

        let backend = Arc::new(ZipDirectoryBackend::open(&zip_path).unwrap());
        let prefixed = DirectoryStore::from_zip_backend(
            zip_path.clone(),
            Arc::clone(&backend),
            "zh_CN/gamedata/excel/",
        );
        assert!(prefixed.exists("sample.json").unwrap());
        assert!(!prefixed.exists("missing.json").unwrap());
        assert!(matches!(
            prefixed.exists("../escape.json"),
            Err(StoreError::UnsafePath(_))
        ));
        assert!(matches!(
            prefixed.read_json("missing.json"),
            Err(StoreError::NotFound(_))
        ));
        assert!(matches!(
            prefixed.read_json("broken.json"),
            Err(StoreError::BadJson { .. })
        ));

        let full = prefixed.read_json("sample.json").unwrap();
        assert_eq!(full["name"], "阿米娅");
        assert_eq!(full["extra"], "drop");

        let typed: Entry = prefixed.read_json_as("sample.json").unwrap();
        assert_eq!(
            typed,
            Entry {
                name: "阿米娅".into(),
                rarity: 5,
            }
        );

        let projected = prefixed
            .read_json_projected(
                "sample.json",
                Projection::Fields(&[("name", Projection::All)]),
            )
            .unwrap();
        assert_eq!(projected["name"], "阿米娅");
        assert!(projected.get("extra").is_none());

        let frozen = prefixed
            .read_json_frozen(
                "sample.json",
                Projection::Fields(&[("rarity", Projection::All)]),
            )
            .unwrap();
        assert_eq!(frozen.to_value()["rarity"], 5);
        assert!(frozen.get("extra").is_none());

        // Empty prefix reads archive root entries directly.
        let root_store =
            DirectoryStore::from_zip_backend(zip_path.clone(), Arc::clone(&backend), "");
        assert_eq!(root_store.read_json("root_only.json").unwrap()["ok"], true);

        // Custom prefix without trailing slash + backslash path normalization.
        let custom_store = DirectoryStore::zip_archive(&zip_path, "custom").unwrap();
        assert_eq!(
            custom_store.read_json(r"sub\item.json").unwrap()["id"],
            "i1"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn directory_store_zip_backend_supports_concurrent_shared_reads() {
        let dir = std::env::temp_dir().join(format!("prts-dirzip-mt-{}", uuid::Uuid::new_v4()));
        let zip_path = dir.join("levels.zip");
        let entries_owned: Vec<(String, Vec<u8>)> = (0..16)
            .map(|i| {
                (
                    format!("zh_CN/gamedata/levels/stage_{i}.json"),
                    format!(r#"{{"index":{i}}}"#).into_bytes(),
                )
            })
            .collect();
        let entry_refs: Vec<(&str, &[u8])> = entries_owned
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_slice()))
            .collect();
        write_zip_entries(&zip_path, &entry_refs).unwrap();

        let backend = Arc::new(ZipDirectoryBackend::open(&zip_path).unwrap());
        let handles: Vec<_> = (0..8)
            .map(|t| {
                let backend = Arc::clone(&backend);
                let zip_path = zip_path.clone();
                std::thread::spawn(move || {
                    let store = DirectoryStore::from_zip_backend(
                        zip_path,
                        backend,
                        "zh_CN/gamedata/levels/",
                    );
                    for round in 0..32 {
                        let idx = (t + round) % 16;
                        let name = format!("stage_{idx}.json");
                        assert!(store.exists(&name).unwrap());
                        let val = store.read_json(&name).unwrap();
                        assert_eq!(val["index"], idx);
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn zip_directory_backend_rejects_unsafe_and_duplicate_member_names() {
        let dir = std::env::temp_dir().join(format!("prts-dirzip-sec-{}", uuid::Uuid::new_v4()));

        for (label, bad_name) in [
            ("parent", "../escape.json"),
            ("nested-parent", "zh_CN/../escape.json"),
            ("absolute", "/zh_CN/a.json"),
            ("backslash-abs", r"\zh_CN\a.json"),
            ("empty-segment", "zh_CN//a.json"),
            ("dot-segment", "zh_CN/./a.json"),
            ("nul-byte", "zh_CN/a\0b.json"),
        ] {
            let zip_path = dir.join(format!("unsafe-{label}.zip"));
            write_zip_entries(&zip_path, &[(bad_name, b"{}")]).unwrap();
            assert!(
                matches!(
                    ZipDirectoryBackend::open(&zip_path),
                    Err(StoreError::UnsafePath(_))
                ),
                "expected UnsafePath for {label} ({bad_name:?})"
            );
        }

        // Exact duplicate member names (crafted by patching raw ZIP filename bytes)
        // must be rejected fail-closed.
        let exact_dup = dir.join("dup-exact.zip");
        write_zip_entries(
            &exact_dup,
            &[
                ("zh_CN/gamedata/excel/a.json", b"{}"),
                ("zh_CN/gamedata/excel/b.json", b"{}"),
            ],
        )
        .unwrap();
        let mut raw = std::fs::read(&exact_dup).unwrap();
        let needle = b"zh_CN/gamedata/excel/b.json";
        let repl = b"zh_CN/gamedata/excel/a.json";
        let mut patched = 0;
        let mut pos = 0;
        while let Some(rel) = raw[pos..].windows(needle.len()).position(|w| w == needle) {
            let at = pos + rel;
            raw[at..at + needle.len()].copy_from_slice(repl);
            pos = at + needle.len();
            patched += 1;
        }
        assert!(patched >= 2, "expected local + central directory headers");
        std::fs::write(&exact_dup, raw).unwrap();
        assert!(
            ZipDirectoryBackend::open(&exact_dup).is_err(),
            "exact duplicate ZIP entry must fail"
        );

        // Slash vs backslash collision must also be rejected fail-closed.
        let slash_dup = dir.join("dup-slash.zip");
        write_zip_entries(
            &slash_dup,
            &[
                ("zh_CN/gamedata/excel/a.json", b"{}"),
                (r"zh_CN\gamedata\excel\a.json", b"{}"),
            ],
        )
        .unwrap();
        let err = ZipDirectoryBackend::open(&slash_dup)
            .err()
            .expect("slash/backslash duplicate ZIP entry must fail");
        assert!(err.to_string().contains("Duplicate ZIP entry"), "{err}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decompression_stops_at_one_byte_over_the_limit() {
        use flate2::read::{ZlibDecoder, ZlibEncoder};
        for size in [64, 65, 4096] {
            let compressed =
                ZlibEncoder::new(std::io::repeat(0).take(size), flate2::Compression::fast());
            let mut output = Vec::new();
            let result = copy_bounded(ZlibDecoder::new(compressed), &mut output, 64);
            assert_eq!(output.len() as u64, size.min(65));
            if size == 64 {
                result.unwrap();
            } else {
                assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::InvalidData);
            }
        }
    }

    #[test]
    fn zip_directory_backend_enforces_entry_byte_limit() {
        let dir = std::env::temp_dir().join(format!("prts-dirzip-cap-{}", uuid::Uuid::new_v4()));
        let zip_path = dir.join("cap.zip");
        let exact = format!(r#"{{"s":"{}"}}"#, "a".repeat(56)); // 64 bytes
        let over = format!(r#"{{"s":"{}"}}"#, "a".repeat(57)); // 65 bytes
        assert_eq!(exact.len(), 64);
        assert_eq!(over.len(), 65);
        write_zip_entries(
            &zip_path,
            &[
                ("exact.json", exact.as_bytes()),
                ("over.json", over.as_bytes()),
            ],
        )
        .unwrap();

        let backend = ZipDirectoryBackend::open(&zip_path).unwrap();
        assert_eq!(
            backend
                .read_to_string_with_limit("exact.json", "exact.json", 64)
                .unwrap(),
            exact
        );
        let err = backend
            .read_to_string_with_limit("over.json", "over.json", 64)
            .unwrap_err();
        assert!(err.to_string().contains("64-byte limit"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn zip_store_close_releases_lazy_database_but_preserves_pinned_snapshot() {
        let dir = std::env::temp_dir().join(format!("prts-zip-close-db-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("story.sqlite");
        let write_db = |path: &Path, marker: &str| {
            let conn = rusqlite::Connection::open(path).unwrap();
            conn.execute_batch(include_str!("../../contracts/sqlite-schema-v1.sql"))
                .unwrap();
            for (k, v) in [
                ("contract", crate::storage::sqlite::CONTRACT),
                ("index_version", "1"),
                ("language", "zh_CN"),
                ("sources_complete", "1"),
                ("derived_complete", "1"),
                ("story_available", "1"),
                ("source_version", marker),
            ] {
                conn.execute("INSERT INTO meta VALUES(?1,?2)", [k, v])
                    .unwrap();
            }
            conn.execute(
                "INSERT INTO source_blobs VALUES('m',2,?1)",
                [b"{}".as_slice()],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO sources VALUES('story','zh_CN/gamedata/excel/story_review_table.json','m')",
                [],
            )
            .unwrap();
        };
        write_db(&db_path, "v1");
        let lazy = ZipStore::new(&db_path);
        let first_db = lazy.database_handle().unwrap().unwrap();
        assert_eq!(
            first_db.metadata("source_version").unwrap().as_deref(),
            Some("v1")
        );
        let weak_lazy = Arc::downgrade(&first_db);
        let pinned_db_path = dir.join("pinned.sqlite");
        write_db(&pinned_db_path, "pinned");
        let pinned_db = crate::storage::sqlite::GameDb::open(&pinned_db_path).unwrap();
        let weak_pinned = Arc::downgrade(&pinned_db);
        let pinned = ZipStore::from_database(pinned_db);

        // Closing the lazy store drops its cached handle (portable on Windows too).
        lazy.close();
        drop(first_db);
        assert!(
            weak_lazy.upgrade().is_none(),
            "lazy opened_database handle must be released by close()"
        );

        // Closing a `from_database` store preserves its pinned snapshot.
        pinned.close();
        assert!(weak_pinned.upgrade().is_some());
        let still_pinned = pinned.database_handle().unwrap().unwrap();
        assert_eq!(
            still_pinned.metadata("source_version").unwrap().as_deref(),
            Some("pinned")
        );

        // On Unix, also verify open-file replacement: before close(), uses_database()
        // and exists() follow the pinned handle; after close(), reopening sees v2.
        #[cfg(unix)]
        {
            let _kept = lazy.database_handle().unwrap().unwrap();
            let replacement = dir.join("story-v2.sqlite");
            write_db(&replacement, "v2");
            std::fs::rename(&replacement, &db_path).unwrap();
            assert!(lazy.uses_database());
            assert!(lazy
                .exists("zh_CN/gamedata/excel/story_review_table.json")
                .unwrap());
            lazy.close();
            drop(_kept);
            let reopened = lazy.database_handle().unwrap().unwrap();
            assert_eq!(
                reopened.metadata("source_version").unwrap().as_deref(),
                Some("v2")
            );
            drop(reopened);
        }

        drop(still_pinned);
        drop(lazy);
        drop(pinned);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn zip_store_stays_bound_to_opened_archive_after_unlink() {
        let dir = std::env::temp_dir().join(format!("prts-zip-pin-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let zip_path = dir.join("story.zip");
        write_zip_entries(&zip_path, &[("zh_CN/a.json", br#"{"ok":1}"#)]).unwrap();
        let store = ZipStore::new(&zip_path);
        assert!(store.opened_identity().unwrap().is_some());
        std::fs::remove_file(&zip_path).unwrap();
        assert!(!store.uses_database());
        assert!(store.exists("zh_CN/a.json").unwrap());
        assert_eq!(store.read_json("zh_CN/a.json").unwrap()["ok"], 1);
        store.close();
        assert!(!store.exists("zh_CN/a.json").unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
