//! Application assembly: shared state, transports, shutdown.
//!
//! P2 splits the TS `config.ts ↔ activation.ts` cycle by construction:
//! `RuntimeConfig` (startup, static) lives in config.rs; the dynamic
//! generation-pointer resolution lives here as `DataState`/`DataView`. A
//! tool call takes one `Arc<DataView>` snapshot and reads that generation
//! for the whole call; sync publishes new pointers and later calls take the
//! new snapshot while in-flight calls keep reading the retained old tree.

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use crate::config::{DataBackend, RuntimeConfig};

pub(crate) mod json;
mod shutdown;
use crate::diagnostics::RuntimeMetrics;
use crate::protocol::http::{self, Shared};
use crate::protocol::session::SessionTable;
use crate::protocol::stdio;

use crate::sync::jobs::Coordinator;
use crate::sync::transport::ReqwestTransport;
use crate::tools::{registry_for, AppHandle};

/// The dynamic data view: what each dataset should actually read right now.
/// `datasets` is the per-generation parsed-table cache (TS datasetAccess
/// slots keyed by activation generation): swapping the view swaps the cache,
/// releasing the old generation's parsed tables with the last reference.
#[derive(Clone)]
pub struct DataView {
    pub excel_root: Option<PathBuf>,
    pub levels_root: Option<PathBuf>,
    pub story_zip: Option<PathBuf>,
    pub(crate) excel_zip: Option<Arc<crate::storage::ZipDirectoryBackend>>,
    pub(crate) levels_zip: Option<Arc<crate::storage::ZipDirectoryBackend>>,
    pub datasets: Arc<crate::domain::datasets::Datasets>,
    pub database: Option<Arc<crate::storage::sqlite::GameDb>>,
}

impl DataView {
    fn unavailable() -> Self {
        Self {
            excel_root: None,
            levels_root: None,
            story_zip: None,
            excel_zip: None,
            levels_zip: None,
            datasets: Arc::new(crate::domain::datasets::Datasets::new()),
            database: None,
        }
    }

    pub fn from_database(
        db: Arc<crate::storage::sqlite::GameDb>,
        excel: PathBuf,
        levels: PathBuf,
    ) -> Result<Self, String> {
        let has = |key| db.metadata(key).map(|value| value.as_deref() == Some("1"));
        Ok(Self {
            excel_root: has("excel_available")?.then_some(excel),
            levels_root: has("levels_available")?.then_some(levels),
            story_zip: has("story_available")?.then(|| db.path.clone()),
            excel_zip: None,
            levels_zip: None,
            datasets: Arc::new(crate::domain::datasets::Datasets::new()),
            database: Some(db),
        })
    }

    pub fn effective_backend(&self) -> &'static str {
        if self.database.is_some() {
            "sqlite"
        } else if self.excel_root.is_some()
            || self.levels_root.is_some()
            || self.story_zip.is_some()
        {
            "json"
        } else {
            "unavailable"
        }
    }

    pub fn database(&self) -> Option<Arc<crate::storage::sqlite::GameDb>> {
        self.database.clone()
    }

    pub fn story_store(&self) -> Option<crate::storage::ZipStore> {
        Some(match &self.database {
            Some(db) => crate::storage::ZipStore::from_database(Arc::clone(db)),
            None => crate::storage::ZipStore::new(self.story_zip.as_ref()?),
        })
    }

    pub fn excel_store(&self) -> Option<crate::storage::DirectoryStore> {
        let root = self.excel_root.clone()?;
        Some(match (&self.database, &self.excel_zip) {
            (Some(db), _) => {
                crate::storage::DirectoryStore::database(root, Arc::clone(db), "excel")
            }
            (None, Some(zip)) => crate::storage::DirectoryStore::from_zip_backend(
                root,
                Arc::clone(zip),
                "zh_CN/gamedata/excel/",
            ),
            (None, None) => crate::storage::DirectoryStore::new(root),
        })
    }

    pub fn levels_store(&self) -> Option<crate::storage::DirectoryStore> {
        let root = self.levels_root.as_ref()?;
        Some(match (&self.database, &self.levels_zip) {
            (Some(db), _) => crate::storage::DirectoryStore::database(
                root.join("zh_CN/gamedata/levels"),
                Arc::clone(db),
                "levels",
            ),
            (None, Some(zip)) => crate::storage::DirectoryStore::from_zip_backend(
                root.clone(),
                Arc::clone(zip),
                "zh_CN/gamedata/levels/",
            ),
            (None, None) => crate::storage::DirectoryStore::new(root.join("zh_CN/gamedata/levels")),
        })
    }
}

/// Resolve only database files: explicit path, active/previous cache, bundle.
fn resolve_database_view(config: &RuntimeConfig) -> DataView {
    let paths = crate::storage::database::candidates(
        config.custom_database.as_deref(),
        &config.database_dir,
        config.bundle_root.as_deref(),
    );
    for candidate in paths {
        let path = &candidate.path;
        if !path.is_file() {
            if config.custom_database.is_some() {
                crate::log_warn(&format!(
                    "Explicit SQLite dataset missing: {}",
                    path.display()
                ));
            }
            continue;
        }
        match crate::storage::database::open_ready(&candidate, config.validation_mode).and_then(
            |db| DataView::from_database(db, config.excel_path.clone(), config.levels_path.clone()),
        ) {
            Ok(view) => {
                if config.custom_database.is_none()
                    && view.excel_root.is_none()
                    && view.levels_root.is_none()
                    && view.story_zip.is_none()
                {
                    continue;
                }
                return view;
            }
            Err(error) => crate::log_warn(&format!(
                "SQLite dataset unavailable ({}): {error}",
                path.display()
            )),
        }
    }
    DataView::unavailable()
}

/// File identity invalidates cached snapshots when a pointer or DB changes.
fn path_token(path: &std::path::Path) -> String {
    let token = crate::storage::identity::path_token(path).unwrap_or_else(|| "null".into());
    format!("{path:?}|{token}")
}

fn database_signature(config: &RuntimeConfig) -> String {
    let mut tokens = vec![
        path_token(&config.database_dir.join("active")),
        path_token(&config.database_dir.join("previous")),
    ];
    for path in crate::storage::database::candidates(
        config.custom_database.as_deref(),
        &config.database_dir,
        config.bundle_root.as_deref(),
    ) {
        tokens.push(path_token(&path.path));
    }
    tokens.join(";")
}

fn resolve_view(config: &RuntimeConfig) -> DataView {
    match config.data_backend {
        DataBackend::Json => json::resolve_view(config),
        DataBackend::Sqlite => {
            let view = resolve_database_view(config);
            if view.database.is_none() && config.allow_json_fallback {
                let fallback = json::resolve_view(config);
                if fallback.effective_backend() == "json" {
                    crate::log_warn("Default SQLite preference: serving JSON fallback because no validated DB is ready; background SQLite sync remains enabled");
                } else {
                    crate::log_warn("Default SQLite preference: neither a validated DB nor JSON fallback is available; awaiting background SQLite sync");
                }
                fallback
            } else {
                view
            }
        }
    }
}

fn activation_signature(config: &RuntimeConfig) -> String {
    match config.data_backend {
        DataBackend::Json => json::activation_signature(config),
        DataBackend::Sqlite if config.allow_json_fallback => format!(
            "{};{}",
            database_signature(config),
            json::activation_signature(config)
        ),
        DataBackend::Sqlite => database_signature(config),
    }
}

/// Shared dynamic data state with signature-keyed snapshot caching: same
/// pointer files → same `Arc<DataView>` (cheap steady state); a changed
/// signature re-resolves. In-flight callers keep their old snapshot.
type CachedView = Option<(String, Arc<DataView>)>;

pub struct DataState {
    config: Arc<RuntimeConfig>,
    cache: Arc<RwLock<CachedView>>,
}

impl DataState {
    pub fn new(config: Arc<RuntimeConfig>) -> Self {
        Self {
            config,
            cache: Arc::new(RwLock::new(None)),
        }
    }

    /// One consistent generation snapshot for a complete tool call.
    pub fn snapshot(&self) -> Arc<DataView> {
        if let Err(error) = crate::sync::source_guard::verify_data(&self.config) {
            crate::log_warn(&error);
            self.invalidate();
            return Arc::new(DataView::unavailable());
        }
        let view = self.snapshot_resolved();
        // A default reader may have started before a custom process bound
        // an empty shared directory. Recheck after resolving/caching files:
        // custom writers publish their immutable marker before those files.
        if let Err(error) = crate::sync::source_guard::verify_data(&self.config) {
            crate::log_warn(&error);
            self.invalidate();
            return Arc::new(DataView::unavailable());
        }
        view
    }

    fn snapshot_resolved(&self) -> Arc<DataView> {
        let signature = activation_signature(&self.config);
        if let Some((cached_signature, view)) = self.cache.read().expect("DataState lock").as_ref()
        {
            if cached_signature == &signature {
                return Arc::clone(view);
            }
        }
        let mut guard = self.cache.write().expect("DataState lock");
        if let Some((cached_signature, view)) = guard.as_ref() {
            if cached_signature == &signature {
                return Arc::clone(view);
            }
        }
        let view = Arc::new(resolve_view(&self.config));
        crate::log_info(&format!(
            "Data backend preference={:?}, effective={}, JSON fallback permitted={}",
            self.config.data_backend,
            view.effective_backend(),
            self.config.allow_json_fallback
        ));
        *guard = Some((signature, Arc::clone(&view)));
        Arc::clone(&view)
    }

    /// Test/refresh hook: force the next snapshot to re-resolve.
    pub fn invalidate(&self) {
        *self.cache.write().expect("DataState lock") = None;
    }

    pub fn config(&self) -> &Arc<RuntimeConfig> {
        &self.config
    }
}

/// Which HTTP entry flavor is starting (docs/04).
pub enum HttpProfile {
    /// `prts-mcp-rust` / `prts-mcp-ts` / `prts-mcp-ts-bun`.
    Ts,
    /// GHCR-compatible `prts-mcp` with PRTS_TRANSPORT=http.
    Ghcr,
}

pub struct App {
    pub(crate) startup_context: Option<crate::cli::settings::Context>,
    pub(crate) startup_report: Option<serde_json::Value>,
    pub config: Arc<RuntimeConfig>,
    pub data: Arc<DataState>,
    pub handle: AppHandle,
    pub tools: Arc<Vec<crate::tools::ToolEntry>>,
}

impl App {
    pub fn from_env() -> Self {
        crate::launcher::watch_parent();
        Self::try_with_config(RuntimeConfig::from_env_with_bundle()).unwrap_or_else(|error| {
            crate::log_err(&error);
            std::process::exit(2);
        })
    }

    pub fn with_config(config: RuntimeConfig) -> Self {
        Self::try_with_config(config).expect("valid data source directories")
    }

    pub fn try_with_config(config: RuntimeConfig) -> Result<Self, String> {
        crate::sync::source_guard::prepare(&config)?;
        let config = Arc::new(config);
        let data = Arc::new(DataState::new(Arc::clone(&config)));
        let handle = AppHandle::from_parts(Arc::clone(&data), &config);
        Ok(Self {
            startup_report: None,
            startup_context: None,
            handle,
            tools: Arc::new(registry_for(config.images_enabled)),
            config,
            data,
        })
    }

    async fn start_control(
        &self,
        transport: &'static str,
        jobs: Arc<Coordinator>,
    ) -> std::io::Result<Option<crate::control::server::Server>> {
        if self.config.control_endpoint.is_none() {
            return Ok(None);
        }
        let mut report = self.startup_report.clone().unwrap_or_else(|| {
            let env = std::env::vars_os()
                .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
                .collect();
            crate::cli::report::configuration(
                &self.config,
                transport,
                None,
                &env,
                &Default::default(),
                &Default::default(),
            )
        });
        report["scope"] = serde_json::json!("runtime");
        if let Some(fields) = report["fields"].as_array_mut() {
            if let Some(field) = fields.iter_mut().find(|f| f["key"] == "PRTS_TRANSPORT") {
                field["value"] = serde_json::json!(transport);
            }
        }
        let name = self.config.instance_name.clone();
        let mut state =
            crate::control::server::State::new(name, transport, report, self.data.clone());
        let context = self.startup_context.clone().unwrap_or_else(|| {
            let mut context =
                crate::cli::settings::Context::capture(None, false, Default::default());
            context.set_profile(if transport == "stdio" {
                "prts-mcp-ts-stdio"
            } else {
                "prts-mcp-ts"
            });
            context
        });
        state.reload = Some(crate::control::reload::Configuration::new(
            context,
            state.configuration.clone(),
            transport,
            self.config.clone(),
            jobs.clone(),
        ));
        state.jobs = Some(jobs);
        crate::control::server::start(Arc::new(state), self.config.control_endpoint.as_deref())
            .await
    }

    /// Background sync tasks (startup cycle + retries + periodic loop).
    /// Spawned on the ambient runtime; cancelled when the process exits.
    fn sync_coordinator(&self) -> std::io::Result<Arc<Coordinator>> {
        let transport = Arc::new(
            ReqwestTransport::with_network(
                self.config.github_mirrors.clone(),
                self.config.github_token.clone(),
                &self.config.network,
            )
            .map_err(std::io::Error::other)?,
        );
        Ok(Coordinator::new(Arc::clone(&self.config), transport))
    }

    pub fn run_http(self) -> std::io::Result<()> {
        self.run_http_profile(HttpProfile::Ts)
    }

    /// HTTP entry flavors (docs/04 入口 profiles): TS-profile bins keep
    /// `Number(PORT)` + the server.ts startup line; the GHCR-compatible
    /// `prts-mcp` bin parses PORT like python `int()` and exits 1 on a
    /// non-numeric value (only reached when PRTS_TRANSPORT=http).
    pub fn run_http_profile(self, profile: HttpProfile) -> std::io::Result<()> {
        let mut builder = tokio::runtime::Builder::new_multi_thread();
        if self.config.data_backend == DataBackend::Sqlite {
            // Seven query slots plus room for sync and async filesystem work.
            builder.max_blocking_threads(8);
        }
        let runtime = builder.enable_all().build()?;
        let signal = Arc::new(std::sync::atomic::AtomicI32::new(0));
        let reason = signal.clone();
        let result = runtime.block_on(async move {
            let jobs = self.sync_coordinator()?;
            let _control = self.start_control("http", jobs.clone()).await?;
            let ready = _control
                .as_ref()
                .map(|c| c.ready.clone())
                .unwrap_or_default();
            let signals = shutdown::Signals::new(jobs.clone(), ready.clone(), reason)?;
            crate::sync::workers::start(jobs.clone());
            let metrics = self.config.metrics_enabled.then(|| {
                Arc::new(RuntimeMetrics::new(
                    self.tools.iter().map(|t| t.name.to_string()),
                ))
            });
            let shared = Arc::new(Shared {
                app: self.handle,
                sessions: Arc::new(SessionTable::with_metrics(
                    self.config.session_idle_timeout_ms,
                    metrics.clone(),
                )),
                env_channel: self.config.output_channel,
                metrics,
                debug_token: self.config.debug_token.clone(),
                tools: self.tools,
            });
            let host = self.config.host.clone();
            let (bind_port, startup_line) = match profile {
                HttpProfile::Ts => {
                    let value = self
                        .config
                        .port_raw
                        .as_deref()
                        .map(crate::config::js_parse_number)
                        .unwrap_or(3000.0);
                    let display = crate::text::numbers::js_number_to_string(value);
                    let bind = crate::config::ts_bind_port(value);
                    let line = format!(
                        "PRTS MCP Server {} listening on {host}:{display} (StreamableHTTP at /mcp)",
                        crate::SERVER_VERSION
                    );
                    (bind, line)
                }
                HttpProfile::Ghcr => {
                    let port: u16 = match self.config.port_raw.as_deref() {
                        None => 3000,
                        Some(raw) => match crate::config::python_int_port(raw) {
                            Ok(v) if (0..=65535).contains(&v) => v as u16,
                            Ok(v) => {
                                return Err(std::io::Error::new(
                                    std::io::ErrorKind::InvalidInput,
                                    format!("invalid port {v}"),
                                ));
                            }
                            Err(_) => {
                                return Err(std::io::Error::new(
                                    std::io::ErrorKind::InvalidInput,
                                    format!("PORT must be numeric, got '{raw}'. Exiting."),
                                ));
                            }
                        },
                    };
                    let line =
                        format!("PRTS-MCP Streamable HTTP listening on {host}:{port} (/mcp)");
                    (port, line)
                }
            };
            let serving = http::run_http(
                shared,
                &host,
                bind_port,
                startup_line,
                Some(ready.clone()),
                shutdown::wait(signals.receiver.clone()),
            );
            tokio::pin!(serving);
            let result = tokio::select! {
                result = &mut serving => result,
                _ = shutdown::wait(signals.receiver.clone()) => {
                    // Long-lived SSE sessions must not hold systemd stop open.
                    tokio::time::timeout(std::time::Duration::from_secs(5), &mut serving).await.unwrap_or(Ok(()))
                }
            };
            ready.store(false, std::sync::atomic::Ordering::Release);
            shutdown::drain(&jobs).await;
            result
        });
        runtime.shutdown_timeout(std::time::Duration::from_secs(2));
        shutdown::finish(&signal);
        result
    }

    pub fn run_stdio(self) -> i32 {
        let mut builder = tokio::runtime::Builder::new_multi_thread();
        if self.config.data_backend == DataBackend::Sqlite {
            // Seven query slots plus room for sync and async filesystem work.
            builder.max_blocking_threads(8);
        }
        let runtime = builder.enable_all().build().expect("tokio runtime builds");
        let signal = Arc::new(std::sync::atomic::AtomicI32::new(0));
        let reason = signal.clone();
        let result = runtime.block_on(async move {
            let jobs = match self.sync_coordinator() {
                Ok(jobs) => jobs,
                Err(error) => {
                    crate::log_err(&error.to_string());
                    return 1;
                }
            };
            let _control = match self.start_control("stdio", jobs.clone()).await {
                Ok(task) => task,
                Err(error) => {
                    crate::log_err(&format!("Local management startup failed: {error}"));
                    return 1;
                }
            };
            let ready = _control
                .as_ref()
                .map(|c| c.ready.clone())
                .unwrap_or_default();
            let signals = match shutdown::Signals::new(jobs.clone(), ready.clone(), reason) {
                Ok(signals) => signals,
                Err(error) => {
                    crate::log_err(&error.to_string());
                    return 1;
                }
            };
            crate::sync::workers::start(jobs.clone());
            if let Some(control) = &_control {
                control
                    .ready
                    .store(true, std::sync::atomic::Ordering::Release);
            }
            let result = tokio::select! {
                code = stdio::run_stdio(
                self.handle,
                (*self.tools).clone(),
                self.config.output_channel,
                ) => code,
                _ = shutdown::wait(signals.receiver.clone()) => 0,
            };
            ready.store(false, std::sync::atomic::Ordering::Release);
            shutdown::drain(&jobs).await;
            result
        });
        runtime.shutdown_timeout(std::time::Duration::from_secs(2));
        shutdown::finish(&signal);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("prts-view-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &std::path::Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn config_for(root: &std::path::Path) -> RuntimeConfig {
        RuntimeConfig::from_lookup(|name| match name {
            "PRTS_DATA_BACKEND" => Some("sqlite".into()),
            "GAMEDATA_PATH" => Some(root.join("gamedata").to_string_lossy().into_owned()),
            "STORYJSON_PATH" => Some(root.join("nope.zip").to_string_lossy().into_owned()),
            _ => None,
        })
    }

    fn database(path: &std::path::Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let db = rusqlite::Connection::open(path).unwrap();
        db.execute_batch(include_str!("../contracts/sqlite-schema-v1.sql"))
            .unwrap();
        for (key, value) in [
            ("contract", "prts-mcp-sqlite/v1"),
            ("index_version", "1"),
            ("language", "zh_CN"),
            ("source_version", "fixture"),
            ("publication_revision", "1"),
            ("sources_complete", "1"),
            ("derived_complete", "1"),
            ("excel_available", "1"),
            ("levels_available", "1"),
            ("story_available", "1"),
        ] {
            db.execute("INSERT INTO meta VALUES(?1,?2)", [key, value])
                .unwrap();
        }
    }

    #[test]
    fn snapshot_tracks_database_activation_and_pins_old_generation() {
        use crate::storage::database::ActiveDatabase;
        let root = temp_root("swap");
        let config = Arc::new(config_for(&root));
        let state = DataState::new(Arc::clone(&config));
        assert!(state.snapshot().database.is_none());
        for name in ["first.sqlite", "second.sqlite"] {
            database(&config.database_dir.join(name));
        }
        let pointer = |file: &str| {
            ActiveDatabase {
                file_name: file.into(),
                source_version: "fixture".into(),
                revision: 1,
                sha256: crate::storage::digest::hash_file(&config.database_dir.join(file)).unwrap(),
            }
            .encode()
            .unwrap()
        };
        write(
            &config.database_dir.join("active"),
            &pointer("first.sqlite"),
        );
        let first = state.snapshot();
        assert!(first.database.is_some());
        assert!(Arc::ptr_eq(&first, &state.snapshot()));
        write(
            &config.database_dir.join("active"),
            &pointer("second.sqlite"),
        );
        let second = state.snapshot();
        assert!(!Arc::ptr_eq(&first, &second));
        assert!(first
            .database
            .as_ref()
            .unwrap()
            .path
            .ends_with("first.sqlite"));
        assert!(second
            .database
            .as_ref()
            .unwrap()
            .path
            .ends_with("second.sqlite"));
        drop((first, second, state));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn default_fallback_switches_to_database_and_retains_inflight_json() {
        use crate::storage::database::ActiveDatabase;
        let root = temp_root("default-fallback");
        let mut config = config_for(&root);
        config.allow_json_fallback = true;
        for name in [
            "character_table.json",
            "handbook_info_table.json",
            "charword_table.json",
            "story_review_table.json",
        ] {
            write(&config.excel_path.join(name), "{}");
        }
        let config = Arc::new(config);
        let state = DataState::new(Arc::clone(&config));
        let fallback = state.snapshot();
        assert!(fallback.database.is_none());
        assert!(fallback.excel_root.is_some());
        assert!(Arc::ptr_eq(&fallback, &state.snapshot()));
        let path = config.database_dir.join("ready.sqlite");
        database(&path);
        let pointer = ActiveDatabase {
            file_name: "ready.sqlite".into(),
            source_version: "fixture".into(),
            revision: 1,
            sha256: crate::storage::digest::hash_file(&path).unwrap(),
        }
        .encode()
        .unwrap();
        write(&config.database_dir.join("active"), &pointer);
        let ready = state.snapshot();
        assert!(ready.database.is_some());
        assert!(fallback.database.is_none());
        assert!(fallback
            .excel_root
            .as_ref()
            .unwrap()
            .join("character_table.json")
            .is_file());
        let mut explicit = (*config).clone();
        explicit.allow_json_fallback = false;
        std::fs::remove_file(config.database_dir.join("active")).unwrap();
        assert!(DataState::new(Arc::new(explicit))
            .snapshot()
            .excel_root
            .is_none());
        drop((state, ready, fallback));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn raw_files_and_story_zip_are_not_runtime_sources() {
        let root = temp_root("raw");
        write(
            &root.join("gamedata/zh_CN/gamedata/excel/character_table.json"),
            "{}",
        );
        write(&root.join("storyjson/zh_CN.zip"), "PK");
        let state = DataState::new(Arc::new(config_for(&root)));
        assert!(state.snapshot().database.is_none());
        assert!(state.snapshot().story_zip.is_none());
        std::fs::remove_dir_all(root).unwrap();
    }
}
