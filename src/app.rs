//! Application assembly: shared state, transports, shutdown.
//!
//! P2 splits the TS `config.ts ↔ activation.ts` cycle by construction:
//! `RuntimeConfig` (startup, static) lives in config.rs; the dynamic
//! generation-pointer resolution lives here in `DataState`. A
//! tool call takes one `Arc<DataView>` snapshot and reads that generation
//! for the whole call; sync publishes new pointers and later calls take the
//! new snapshot while in-flight calls keep reading the retained old tree.

pub use crate::domain::view::DataView;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::config::{DataBackend, RuntimeConfig};

pub(crate) mod json;
mod shutdown;
use crate::diagnostics::RuntimeMetrics;
use crate::protocol::http::{self, Shared};
use crate::protocol::session::SessionTable;
use crate::protocol::stdio;

use crate::storage::database;
use crate::sync::jobs::Coordinator;
use crate::sync::transport::ReqwestTransport;
use crate::tools::{registry_for, AppHandle};

/// Resolve only database files: explicit path, active/previous cache, bundle.
fn resolve_database_view(config: &RuntimeConfig) -> DataView {
    let paths = database::candidates(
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
        match database::open_ready(&candidate, config.validation_mode).and_then(|db| {
            DataView::from_database(db, config.excel_path.clone(), config.levels_path.clone())
        }) {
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
        path_token(&config.database_dir.join(database::ACTIVE)),
        path_token(&config.database_dir.join(database::PREVIOUS)),
    ];
    for path in database::candidates(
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

const SNAPSHOT_WAIT_POLL: Duration = Duration::from_millis(20);

#[derive(Default)]
struct SnapshotSlotState {
    view: Option<Arc<DataView>>,
    initializing: bool,
}

#[derive(Default)]
struct SnapshotSlot {
    state: Mutex<SnapshotSlotState>,
    ready: Condvar,
}

struct SnapshotInitGuard<'a> {
    slot: &'a SnapshotSlot,
    done: bool,
}

impl Drop for SnapshotInitGuard<'_> {
    fn drop(&mut self) {
        if !self.done {
            if let Ok(mut state) = self.slot.state.lock() {
                state.initializing = false;
            }
            self.slot.ready.notify_all();
        }
    }
}

impl SnapshotSlot {
    fn get_or_init(
        &self,
        cancellable: bool,
        init: impl FnOnce() -> Arc<DataView>,
    ) -> Result<Arc<DataView>, String> {
        let mut state = self.state.lock().expect("snapshot slot lock");
        loop {
            if cancellable {
                crate::text::cancellation::check()?;
            }
            if let Some(view) = state.view.as_ref() {
                return Ok(Arc::clone(view));
            }
            if !state.initializing {
                state.initializing = true;
                break;
            }
            if cancellable {
                let (next, _) = self
                    .ready
                    .wait_timeout(state, SNAPSHOT_WAIT_POLL)
                    .expect("snapshot slot lock");
                state = next;
            } else {
                state = self.ready.wait(state).expect("snapshot slot lock");
            }
        }
        drop(state);

        let mut guard = SnapshotInitGuard {
            slot: self,
            done: false,
        };
        let view = init();
        {
            let mut state = self.state.lock().expect("snapshot slot lock");
            state.view = Some(Arc::clone(&view));
            state.initializing = false;
            guard.done = true;
        }
        self.ready.notify_all();
        if cancellable {
            crate::text::cancellation::check()?;
        }
        Ok(view)
    }
}

/// Shared dynamic data state with signature-keyed snapshot caching: same
/// pointer files → same `Arc<DataView>` (cheap steady state); a changed
/// signature re-resolves. In-flight callers keep their old snapshot.
struct CachedView {
    signature: String,
    generation: u64,
    view: Arc<SnapshotSlot>,
}

static DATA_STATE_ID_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[derive(Default)]
struct DataStateCache {
    entry: Option<CachedView>,
    epoch: u64,
}

pub struct DataState {
    lineage: Arc<crate::domain::datasets::LineageToken>,
    config: Arc<RuntimeConfig>,
    cache: Mutex<DataStateCache>,
}

impl DataState {
    pub fn new(config: Arc<RuntimeConfig>) -> Self {
        let state_id = DATA_STATE_ID_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self {
            lineage: Arc::new(crate::domain::datasets::LineageToken::new(state_id)),
            config,
            cache: Mutex::new(DataStateCache::default()),
        }
    }

    /// One consistent generation snapshot for a complete tool call.
    pub fn snapshot(&self) -> Arc<DataView> {
        self.snapshot_inner(false)
            .expect("non-cancellable snapshot cannot be cancelled")
    }

    /// Cooperative-cancellation variant for bounded request/diagnostics workers:
    /// waiters blocked on a cold signature open exit promptly on cancellation
    /// while the initializer finishes safely.
    pub(crate) fn snapshot_cancellable(&self) -> Result<Arc<DataView>, String> {
        crate::text::cancellation::check()?;
        self.snapshot_inner(true)
    }

    fn snapshot_inner(&self, cancellable: bool) -> Result<Arc<DataView>, String> {
        if let Err(error) = crate::sync::source_guard::verify_data(&self.config) {
            crate::log_warn(&error);
            self.invalidate();
            return Ok(Arc::new(DataView::unavailable()));
        }
        let view = self.snapshot_resolved(cancellable)?;
        // A default reader may have started before a custom process bound
        // an empty shared directory. Recheck after resolving/caching files:
        // custom writers publish their immutable marker before those files.
        if let Err(error) = crate::sync::source_guard::verify_data(&self.config) {
            crate::log_warn(&error);
            self.invalidate();
            return Ok(Arc::new(DataView::unavailable()));
        }
        if cancellable {
            crate::text::cancellation::check()?;
        }
        Ok(view)
    }

    fn snapshot_resolved(&self, cancellable: bool) -> Result<Arc<DataView>, String> {
        // Share a single cold open per signature. Hashing and dropping an old
        // generation happen outside the cache lock. Validate the cache epoch
        // before installing a replacement slot so a paused stale signature
        // probe never evicts a newer activation slot installed while it probed.
        let (slot, generation, previous) = loop {
            let observed_epoch = self.cache.lock().expect("DataState lock").epoch;
            let signature = activation_signature(&self.config);
            if cancellable {
                crate::text::cancellation::check()?;
            }
            let mut cache = self.cache.lock().expect("DataState lock");
            if let Some(entry) = cache.entry.as_ref() {
                if entry.signature == signature {
                    break (Arc::clone(&entry.view), entry.generation, None);
                }
            }
            if cache.epoch != observed_epoch {
                continue;
            }
            let generation = crate::diagnostics::next_cache_generation();
            let replaced = cache.entry.replace(CachedView {
                signature,
                generation,
                view: Arc::default(),
            });
            cache.epoch = cache.epoch.wrapping_add(1);
            if replaced.is_some() {
                crate::diagnostics::advance_activation_generation(self.lineage.id(), generation);
            }
            let entry = cache.entry.as_ref().expect("snapshot slot installed");
            break (Arc::clone(&entry.view), entry.generation, replaced);
        };
        let resolved = slot.get_or_init(cancellable, || {
            let view = Arc::new(
                resolve_view(&self.config).with_lineage(Arc::clone(&self.lineage), generation),
            );
            crate::log_info(&format!(
                "Data backend preference={:?}, effective={}, JSON fallback permitted={}",
                self.config.data_backend,
                view.effective_backend(),
                self.config.allow_json_fallback
            ));
            view
        });
        // Keep the previous generation (and its GameDb strong Arc) alive until
        // resolve_view finishes so unchanged databases stay in the weak registry.
        drop(previous);
        resolved
    }

    /// Test/refresh hook: force the next snapshot to re-resolve.
    pub fn invalidate(&self) {
        let mut cache = self.cache.lock().expect("DataState lock");
        let previous = cache.entry.take();
        cache.epoch = cache.epoch.wrapping_add(1);
        if previous.is_some() {
            let generation = crate::diagnostics::next_cache_generation();
            crate::diagnostics::advance_activation_generation(self.lineage.id(), generation);
        }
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
    pub(crate) startup_context: Option<crate::config::settings::Context>,
    pub(crate) startup_report: Option<serde_json::Value>,
    pub config: Arc<RuntimeConfig>,
    pub data: Arc<DataState>,
    pub handle: AppHandle,
    pub tools: Arc<Vec<crate::tools::ToolEntry>>,
}

fn server_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    // Leave room beyond the seven query slots and two local image jobs
    // for background sync, control requests, diagnostics and Tokio file I/O.
    tokio::runtime::Builder::new_multi_thread()
        .max_blocking_threads(32)
        .enable_all()
        .build()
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
                .filter_map(|(k, v)| {
                    let k = k.into_string().ok()?;
                    let v = if k == "PRTS_CONTROL_ENDPOINT" {
                        v.to_string_lossy().into_owned()
                    } else {
                        crate::config::environment_string(&k, v)?
                    };
                    Some((k, v))
                })
                .collect();
            crate::config::report::configuration(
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
                crate::config::settings::Context::capture(None, false, Default::default());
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
            ReqwestTransport::with_network_and_dropped(
                self.config.github_mirrors.clone(),
                &self.config.github_mirror_dropped_indices,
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
        let runtime = server_runtime()?;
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
        let runtime = server_runtime().expect("tokio runtime builds");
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
    use std::path::PathBuf;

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
    fn invalidation_during_cold_open_cannot_republish_the_old_snapshot() {
        let root = temp_root("cold-open");
        let path = root.join("fixture.sqlite");
        database(&path);
        let mut config = config_for(&root);
        config.custom_database = Some(path.clone());
        let state = Arc::new(DataState::new(Arc::new(config)));

        // Pause the cold reader exactly at admission, before hashing or SQLite I/O.
        let flight = crate::storage::admission::flight(&path).unwrap();
        let gate = flight.lock().unwrap();
        let reader = Arc::clone(&state);
        let opening = std::thread::spawn(move || reader.snapshot());
        let start = std::time::Instant::now();
        while Arc::strong_count(&flight) == 1 {
            assert!(!opening.is_finished() && start.elapsed().as_secs() < 5);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(state.cache.try_lock().is_ok());
        state.invalidate();
        drop(gate);
        let old = opening.join().unwrap();
        assert!(old.database.is_some());
        let current = state.snapshot();
        assert!(!Arc::ptr_eq(&old, &current));
        assert!(Arc::ptr_eq(&current, &state.snapshot()));
        drop((old, current, state));
        std::fs::remove_dir_all(root).unwrap();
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

    #[test]
    fn sync_coordinator_uses_mutated_runtime_config_github_mirrors() {
        let mut config = RuntimeConfig::from_lookup(|name| match name {
            "GITHUB_MIRRORS" => Some("https://old.example,///".into()),
            _ => None,
        });
        config.github_mirrors = vec!["https://new.example".into()];
        let app = App::with_config(config);
        let coordinator = app.sync_coordinator().expect("sync coordinator builds");
        assert_eq!(
            coordinator.snapshot().transport.mirrors(),
            vec!["https://new.example".to_string()]
        );

        let mut cleared = RuntimeConfig::from_lookup(|name| match name {
            "GITHUB_MIRRORS" => Some("https://old.example".into()),
            _ => None,
        });
        cleared.github_mirrors.clear();
        let cleared_coordinator = App::with_config(cleared)
            .sync_coordinator()
            .expect("sync coordinator builds");
        assert!(cleared_coordinator
            .snapshot()
            .transport
            .mirrors()
            .is_empty());
    }

    #[test]
    fn snapshot_replacement_reuses_unchanged_database_handle() {
        let root = temp_root("reuse-db");
        let mut config = config_for(&root);
        let db_path = config.database_dir.join("ready.sqlite");
        database(&db_path);
        config.custom_database = Some(db_path.clone());
        config.allow_json_fallback = true;
        let state = DataState::new(Arc::new(config.clone()));
        let first = state.snapshot();
        let weak_db = Arc::downgrade(first.database.as_ref().expect("first db"));
        let first_ptr = Arc::as_ptr(&first);
        // Drop the caller's strong handle so DataState's `previous` slot is
        // the only owner keeping the GameDb weak-registry entry alive across swap.
        drop(first);
        // Trigger an unrelated signature change (e.g., an active pointer file
        // while custom_database keeps pointing to ready.sqlite).
        write(&config.database_dir.join("active"), "unrelated\n");
        let second = state.snapshot();
        let second_db = second.database.as_ref().expect("second db");
        assert_ne!(first_ptr, Arc::as_ptr(&second));
        let upgraded = weak_db
            .upgrade()
            .expect("unchanged GameDb handle reused across snapshot replacement");
        assert!(Arc::ptr_eq(&upgraded, second_db));
        drop((state, second, upgraded));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cancelled_snapshot_waiter_exits_while_initializer_runs() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::mpsc;

        struct ReleaseOnDrop(Arc<AtomicBool>);
        impl Drop for ReleaseOnDrop {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }

        let slot = Arc::new(SnapshotSlot::default());
        let (started_tx, started_rx) = mpsc::channel();
        let release = Arc::new(AtomicBool::new(false));
        let release_guard = ReleaseOnDrop(Arc::clone(&release));

        let init_slot = Arc::clone(&slot);
        let init_release = Arc::clone(&release);
        let initializer = std::thread::spawn(move || {
            init_slot
                .get_or_init(false, || {
                    let _ = started_tx.send(());
                    while !init_release.load(Ordering::Acquire) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Arc::new(DataView::unavailable())
                })
                .unwrap()
        });
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("initializer should start");

        let token = Arc::new(AtomicBool::new(false));
        let (waiter_tx, waiter_rx) = mpsc::channel();
        let w_slot = Arc::clone(&slot);
        let w_token = Arc::clone(&token);
        let waiter = std::thread::spawn(move || {
            let _scope = crate::text::cancellation::Scope::enter(w_token);
            let res = w_slot
                .get_or_init(true, || unreachable!("waiter must not initialize"))
                .map(|_| ());
            let _ = waiter_tx.send(res);
        });
        std::thread::sleep(Duration::from_millis(15));
        token.store(true, Ordering::Release);

        let waiter_res = waiter_rx.recv_timeout(Duration::from_secs(2));
        let init_still_blocked = !release.load(Ordering::Acquire);
        drop(release_guard);
        let initialized = initializer.join().unwrap();
        let _ = waiter.join();

        let err = waiter_res
            .expect("cancelled snapshot waiter timed out while initializer was running")
            .expect_err("cancelled snapshot waiter must fail");
        assert!(!err.is_empty());
        assert!(init_still_blocked);
        assert!(initialized.database.is_none());
    }
}
