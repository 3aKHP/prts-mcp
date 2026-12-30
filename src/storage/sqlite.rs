//! Immutable SQLite dataset; all source fields remain recoverable.
mod uri;

use flate2::read::ZlibDecoder;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};

pub const APPLICATION_ID: i32 = 0x50525453;
pub const SCHEMA_VERSION: i32 = 1;
pub const INDEX_VERSION: i32 = 1;
pub const CONTRACT: &str = "prts-mcp-sqlite/v1";
type SharedDatabases = HashMap<(PathBuf, String), Weak<GameDb>>;
static DATABASES: OnceLock<Mutex<SharedDatabases>> = OnceLock::new();

pub(crate) enum RawBlobError {
    /// SQLite query or lock error (retryable storage failure).
    Storage(String),
    /// Zlib decompression or decoded-size-limit error (permanent blob corruption).
    CorruptBlob(std::io::Error),
}

pub struct GameDb {
    pub path: PathBuf,
    pub(crate) identity: String,
    checked: AtomicUsize,
    pub(crate) connection: Mutex<Connection>,
    scans: [Mutex<Connection>; 2],
    searches: Mutex<Connection>,
    pub(crate) objects: super::objects::Objects,
    pub(crate) story_filters: super::block_filters::BlockFilters,
    next_scan: AtomicUsize,
    _lease: Option<std::fs::File>,
}

fn err(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn reader_with_mode(path: &Path, immutable: bool) -> Result<Connection, String> {
    let immutable_url = if immutable {
        Some(uri::immutable(path)?)
    } else {
        None
    };
    let connection = Connection::open_with_flags(
        immutable_url.as_ref().map(Path::new).unwrap_or(path),
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | if immutable {
                OpenFlags::SQLITE_OPEN_URI
            } else {
                OpenFlags::empty()
            },
    )
    .map_err(err)?;
    connection.execute_batch("PRAGMA cache_size=-2048; PRAGMA mmap_size=0; PRAGMA query_only=ON; PRAGMA trusted_schema=OFF;").map_err(err)?;
    Ok(connection)
}

fn verify_schema(connection: &Connection) -> Result<(), String> {
    for sql in [
        "SELECT namespace,path,sha256 FROM sources LIMIT 0",
        "SELECT sha256,raw_len,body FROM source_blobs LIMIT 0",
        "SELECT dataset,bucket,key,ordinal,payload,aux FROM entities LIMIT 0",
        "SELECT dataset,name,key,ordinal FROM names LIMIT 0",
        "SELECT scope,ordinal,text,payload FROM searches LIMIT 0",
        "SELECT scope,block,first_ordinal,last_ordinal,payload FROM search_blocks LIMIT 0",
        "SELECT id FROM story_events LIMIT 0",
        "SELECT ordinal,event,story_key,code,name,line_count FROM story_chapters LIMIT 0",
        "SELECT id,chapter,line,kind,role,role_fold,text,text_fold FROM story_lines LIMIT 0",
        "SELECT chapter,block,first_line,last_line,payload FROM story_blocks LIMIT 0",
        "SELECT event,role,count FROM story_speakers LIMIT 0",
        "SELECT enemy,ordinal,stage,count FROM enemy_appearances LIMIT 0",
    ] {
        connection.prepare(sql).map_err(err)?;
    }
    Ok(())
}

impl GameDb {
    pub(crate) fn search_connection(&self) -> Result<MutexGuard<'_, Connection>, String> {
        self.searches.lock().map_err(err)
    }
    /// A fixed scan pool isolates ordinary entity reads from long regex scans.
    /// Two bounded page caches are shared across all clients in a generation.
    pub(crate) fn scan_connection(&self) -> Result<MutexGuard<'_, Connection>, String> {
        for connection in &self.scans {
            if let Ok(guard) = connection.try_lock() {
                return Ok(guard);
            }
        }
        self.scans[self.next_scan.fetch_add(1, Ordering::Relaxed) % self.scans.len()]
            .lock()
            .map_err(err)
    }

    pub fn open(path: &Path) -> Result<Arc<Self>, String> {
        let flight = super::admission::flight(path)?;
        let _guard = flight.lock().map_err(err)?;
        if let Some(db) = Self::cached(path)? {
            return Ok(db);
        }
        let db = Self::open_detached(path)?;
        Self::retain(&db)?;
        Ok(db)
    }

    pub(crate) fn cached(path: &Path) -> Result<Option<Arc<Self>>, String> {
        let databases = DATABASES.get_or_init(Mutex::default).lock().map_err(err)?;
        let identity = super::identity::path_token(path).ok_or("SQLite file is unavailable")?;
        Ok(databases
            .get(&(path.to_owned(), identity))
            .and_then(Weak::upgrade))
    }

    pub(crate) fn retain(db: &Arc<Self>) -> Result<(), String> {
        let identity = db.identity.clone();
        let mut databases = DATABASES.get_or_init(Mutex::default).lock().map_err(err)?;
        databases.retain(|_, value| value.strong_count() > 0);
        databases.insert((db.path.clone(), identity), Arc::downgrade(db));
        Ok(())
    }

    pub fn open_detached(path: &Path) -> Result<Arc<Self>, String> {
        Self::open_checked(path, true)
    }

    /// Only the sync verifier may defer page checks to its full integrity pass.
    pub(crate) fn for_verification(path: &Path) -> Result<Arc<Self>, String> {
        Self::open_checked(path, false)
    }

    /// Administrative inspection must not create WAL/SHM files or validation stamps.
    /// Callers check the observed identity after use; active writers invalidate the result.
    pub(crate) fn for_inspection(path: &Path) -> Result<Arc<Self>, String> {
        for suffix in ["-wal", "-journal"] {
            let mut sidecar = path.as_os_str().to_owned();
            sidecar.push(suffix);
            match std::fs::metadata(PathBuf::from(sidecar)) {
                Ok(meta) if meta.len() > 0 => {
                    return Err(
                        "数据库有未清理的 WAL/journal；请先由写入方关闭并完成 checkpoint".into(),
                    )
                }
                Ok(_) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.to_string()),
            }
        }
        Self::open_checked_with(path, false, true)
    }

    fn open_checked(path: &Path, quick: bool) -> Result<Arc<Self>, String> {
        Self::open_checked_with(path, quick, false)
    }

    fn open_checked_with(path: &Path, quick: bool, immutable: bool) -> Result<Arc<Self>, String> {
        let observed = super::validation::Observation::begin(path)?;
        let quick = quick && !super::validation::contains(path, None);
        let lease_path = super::database::lease_path(path);
        let lease = match std::fs::File::open(lease_path) {
            Ok(file) => {
                file.try_lock_shared().map_err(err)?;
                Some(file)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.to_string()),
        };
        let connection = reader_with_mode(path, immutable)?;
        let application: i32 = connection
            .pragma_query_value(None, "application_id", |r| r.get(0))
            .map_err(err)?;
        let schema: i32 = connection
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .map_err(err)?;
        if application != APPLICATION_ID || schema != SCHEMA_VERSION {
            return Err(format!(
                "unsupported SQLite dataset: application={application}, schema={schema}"
            ));
        }
        let complete: Option<String> = connection
            .query_row(
                "SELECT value FROM meta WHERE key='sources_complete'",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(err)?;
        if complete.as_deref() != Some("1") {
            return Err("incomplete SQLite dataset".into());
        }
        for (key, wanted) in [
            ("contract", CONTRACT),
            ("index_version", "1"),
            ("language", "zh_CN"),
        ] {
            let value: Option<String> = connection
                .query_row("SELECT value FROM meta WHERE key=?1", [key], |r| r.get(0))
                .optional()
                .map_err(err)?;
            if value.as_deref() != Some(wanted) {
                return Err(format!("unsupported SQLite {key}: {value:?}"));
            }
        }
        verify_schema(&connection)?;
        // Validate pages once per opened identity, before publishing the shared
        // handle. Steady-state snapshots reuse the admitted connection pool.
        if quick {
            Self::quick_connection(&connection)?;
        }
        let db = Arc::new(Self {
            path: path.to_owned(),
            identity: observed.identity().into(),
            checked: AtomicUsize::new(usize::from(quick)),
            connection: Mutex::new(connection),
            scans: [
                Mutex::new(reader_with_mode(path, immutable)?),
                Mutex::new(reader_with_mode(path, immutable)?),
            ],
            searches: Mutex::new(reader_with_mode(path, immutable)?),
            objects: super::objects::Objects::default(),
            story_filters: super::block_filters::BlockFilters::default(),
            next_scan: AtomicUsize::new(0),
            _lease: lease,
        });
        observed.check()?;
        Ok(db)
    }

    fn quick_connection(connection: &Connection) -> Result<(), String> {
        let check: String = connection
            .query_row("PRAGMA quick_check", [], |r| r.get(0))
            .map_err(err)?;
        if check != "ok" {
            return Err(format!("SQLite quick_check failed: {check}"));
        }
        Ok(())
    }

    pub(crate) fn quick_check(&self) -> Result<(), String> {
        Self::quick_connection(&*self.connection.lock().map_err(err)?)
    }

    pub(crate) fn check_custom(&self, strict: bool) -> Result<(), String> {
        let level = if strict { 2 } else { 1 };
        if !cfg!(windows) && self.checked.load(Ordering::Acquire) >= level {
            return Ok(());
        }
        if strict {
            self.verify_contents()?;
        } else {
            self.quick_check()?;
        }
        self.checked.fetch_max(level, Ordering::Release);
        Ok(())
    }

    pub fn metadata(&self, key: &str) -> Result<Option<String>, String> {
        self.connection
            .lock()
            .map_err(err)?
            .query_row("SELECT value FROM meta WHERE key=?1", [key], |r| r.get(0))
            .optional()
            .map_err(err)
    }

    pub fn exists(&self, namespace: &str, path: &str) -> Result<bool, String> {
        self.connection
            .lock()
            .map_err(err)?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sources WHERE namespace=?1 AND path=?2)",
                params![namespace, path],
                |r| r.get(0),
            )
            .map_err(err)
    }

    pub fn raw(&self, namespace: &str, path: &str) -> Result<Vec<u8>, String> {
        self.raw_optional(namespace, path)
            .map_err(|e| match e {
                RawBlobError::Storage(msg) => msg,
                RawBlobError::CorruptBlob(io_err) => io_err.to_string(),
            })?
            .ok_or_else(|| format!("source not found: {namespace}/{path}"))
    }

    /// Read and decompress one source blob, returning `Ok(None)` strictly when
    /// the source row is absent, `Err(RawBlobError::Storage(_))` for transient
    /// SQLite query/lock errors or request cancellation, and
    /// `Err(RawBlobError::CorruptBlob(_))` for permanent dataset corruption
    /// (dangling source blob reference, decompression error, or size-limit
    /// violation).
    pub(crate) fn raw_optional(
        &self,
        namespace: &str,
        path: &str,
    ) -> Result<Option<Vec<u8>>, RawBlobError> {
        use rusqlite::OptionalExtension as _;
        let conn = self
            .connection
            .lock()
            .map_err(|e| RawBlobError::Storage(err(e)))?;
        crate::text::cancellation::check().map_err(RawBlobError::Storage)?;
        let row: Option<Option<Vec<u8>>> = conn
            .query_row(
                "SELECT b.body FROM sources s LEFT JOIN source_blobs b ON b.sha256=s.sha256 WHERE s.namespace=?1 AND s.path=?2",
                params![namespace, path],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| match e {
                rusqlite::Error::InvalidColumnType(..)
                | rusqlite::Error::FromSqlConversionFailure(..) => {
                    RawBlobError::CorruptBlob(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        err(e),
                    ))
                }
                other => RawBlobError::Storage(err(other)),
            })?;
        drop(conn);
        let Some(body_opt) = row else {
            return Ok(None);
        };
        let Some(body) = body_opt else {
            return Err(RawBlobError::CorruptBlob(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("source blob missing: {namespace}/{path}"),
            )));
        };
        let mut decoded = Vec::new();
        super::store::copy_bounded(
            ZlibDecoder::new(body.as_slice()),
            &mut decoded,
            super::store::MAX_ZIP_ENTRY_BYTES,
        )
        .map_err(RawBlobError::CorruptBlob)?;
        Ok(Some(decoded))
    }

    pub fn read_json(&self, namespace: &str, path: &str) -> Result<Value, String> {
        serde_json::from_slice(&self.raw(namespace, path)?).map_err(err)
    }

    pub fn entity(&self, dataset: &str, bucket: &str, key: &str) -> Result<Option<Value>, String> {
        let text: Option<String> = self
            .connection
            .lock()
            .map_err(err)?
            .query_row(
                "SELECT payload FROM entities WHERE dataset=?1 AND bucket=?2 AND key=?3",
                params![dataset, bucket, key],
                |r| r.get(0),
            )
            .optional()
            .map_err(err)?;
        text.map(|text| serde_json::from_str(&text).map_err(err))
            .transpose()
    }

    pub fn entity_map(
        &self,
        dataset: &str,
        bucket: &str,
        key: Option<&str>,
        aux: Option<&str>,
    ) -> Result<Map<String, Value>, String> {
        crate::text::cancellation::check()?;
        // Whole-bucket reads share the scan pool so a cold search does not
        // monopolize the connection used for ordinary point lookups.
        let connection = if key.is_none() && aux.is_none() {
            self.scan_connection()?
        } else {
            self.connection.lock().map_err(err)?
        };
        let key_clause = if key.is_some() {
            "key=?3"
        } else {
            "?3 IS NULL"
        };
        let aux_clause = if aux.is_some() {
            "aux=?4"
        } else {
            "?4 IS NULL"
        };
        let sql=format!("SELECT key,payload FROM entities WHERE dataset=?1 AND bucket=?2 AND {key_clause} AND {aux_clause} ORDER BY ordinal");
        let mut statement = connection.prepare_cached(&sql).map_err(err)?;
        let mut rows = statement
            .query(params![dataset, bucket, key, aux])
            .map_err(err)?;
        let mut map = Map::new();
        while let Some(row) = rows.next().map_err(err)? {
            crate::text::cancellation::check()?;
            let text = row.get_ref(1).map_err(err)?.as_str().map_err(err)?;
            map.insert(
                row.get(0).map_err(err)?,
                serde_json::from_str(text).map_err(err)?,
            );
        }
        Ok(map)
    }

    pub fn enemy_appearances(&self, enemy: &str) -> Result<Vec<(String, i64)>, String> {
        let connection = self.connection.lock().map_err(err)?;
        let mut statement = connection
            .prepare_cached(
                "SELECT stage,count FROM enemy_appearances WHERE enemy=?1 ORDER BY ordinal",
            )
            .map_err(err)?;
        let rows = statement
            .query_map([enemy], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(err)
    }

    pub fn names(&self, dataset: &str) -> Result<Vec<(String, String)>, String> {
        let connection = self.connection.lock().map_err(err)?;
        let mut statement = connection
            .prepare_cached("SELECT name,key FROM names WHERE dataset=?1 ORDER BY ordinal")
            .map_err(err)?;
        let rows = statement
            .query_map([dataset], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(err)
    }

    pub fn name_id(&self, dataset: &str, name: &str) -> Result<Option<String>, String> {
        self.connection
            .lock()
            .map_err(err)?
            .query_row(
                "SELECT key FROM names WHERE dataset=?1 AND name=?2",
                params![dataset, name],
                |r| r.get(0),
            )
            .optional()
            .map_err(err)
    }

    pub fn derived_ready(&self) -> bool {
        self.metadata("derived_complete").ok().flatten().as_deref() == Some("1")
    }

    pub fn verify(&self) -> Result<(), String> {
        self.verify_contents()?;
        verify_schema(&*self.connection.lock().map_err(err)?)
    }

    pub(crate) fn verify_contents(&self) -> Result<(), String> {
        #[cfg(test)]
        FULL_CHECKS.with(|count| count.set(count.get() + 1));
        let connection = self.connection.lock().map_err(err)?;
        let check: String = connection
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .map_err(err)?;
        if check != "ok" {
            return Err(check);
        }
        let mut foreign = connection
            .prepare("PRAGMA foreign_key_check")
            .map_err(err)?;
        if foreign
            .query([])
            .map_err(err)?
            .next()
            .map_err(err)?
            .is_some()
        {
            return Err("SQLite source archive has missing blobs".into());
        }
        if !self.derived_ready_unlocked(&connection)? {
            return Err("missing derived data".into());
        }
        Ok(())
    }

    fn derived_ready_unlocked(&self, connection: &Connection) -> Result<bool, String> {
        Ok(connection
            .query_row(
                "SELECT value FROM meta WHERE key='derived_complete'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(err)?
            .as_deref()
            == Some("1"))
    }
}

pub fn is_database(path: &Path) -> bool {
    let mut header = [0u8; 16];
    std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .is_ok()
        && &header == b"SQLite format 3\0"
}

#[cfg(test)]
thread_local! {
    pub(crate) static FULL_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[test]
fn immutable_reader_opens_the_literal_filename() {
    let path = std::env::temp_dir().join(format!("图 # %23 {}.sqlite", uuid::Uuid::new_v4()));
    Connection::open(&path)
        .unwrap()
        .execute_batch("PRAGMA user_version=42;")
        .unwrap();
    let db = reader_with_mode(&path, true).unwrap();
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |row| row.get::<_, i32>(0))
            .unwrap(),
        42
    );
    drop(db);
    std::fs::remove_file(path).unwrap();
}
