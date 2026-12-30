//! Tool parameter boundaries, thin dispatch and unified result wrapping.

pub mod artwork_tools;
pub mod gamedata_tools;
mod mode_tools;
pub mod output;
pub mod story_tools;
pub mod wiki_tools;
pub mod zodish;

use std::future::Future;
use std::pin::Pin;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::Semaphore;

pub use output::OutputChannel;

/// A tool call's future: the Wiki/image dispatchers await network I/O, so the
/// dispatch entry is an async fn behind a boxed future (TS handlers are
/// async functions on the same boundary).
pub type DispatchFuture<'a> = Pin<Box<dyn Future<Output = DispatchResult> + Send + 'a>>;

pub type DispatchFn = for<'a> fn(&'a AppHandle, &'a Value) -> DispatchFuture<'a>;

/// A registered tool's public declaration and dispatch entry point.
#[derive(Clone)]
pub struct ToolEntry {
    pub name: &'static str,
    pub declaration: Value,
    pub dispatch: DispatchFn,
}

pub enum DispatchResult {
    /// Tool-level outcome (may itself carry an error text with isError).
    Outcome(crate::tools::output::ToolOutcome),
    /// JSON-RPC level failure (unknown tool, malformed arguments envelope).
    RpcError(i64, String),
}

/// Read-only handle the tool layer needs: dynamic data state + the static
/// sync-target paths the missing-data messages print (exactly the TS
/// `cfg.excelPath`/`cfg.levelsPath` the oracle shows, not the effective
/// generation directory).
#[derive(Clone)]
pub struct AppHandle {
    pub data: std::sync::Arc<crate::app::DataState>,
    pub excel_missing_message: String,
    wiki: std::sync::Arc<std::sync::OnceLock<crate::wiki::client::ReqwestWikiTransport>>,
}

impl AppHandle {
    pub fn from_parts(
        data: std::sync::Arc<crate::app::DataState>,
        config: &crate::config::RuntimeConfig,
    ) -> Self {
        let excel_missing_message = format!(
            "关卡数据暂不可用。容器启动时的 auto-sync 可能仍在进行中，请稍后重试；若持续出现此提示，请检查网络连接或提供 GITHUB_TOKEN 以降低限速风险。（当前同步目标路径：{}）",
            config.excel_path.display()
        );
        Self {
            data,
            excel_missing_message,
            wiki: Default::default(),
        }
    }

    pub fn from_config(config: &crate::config::RuntimeConfig) -> Self {
        let data = std::sync::Arc::new(crate::app::DataState::new(std::sync::Arc::new(
            config.clone(),
        )));
        Self::from_parts(data, config)
    }

    /// All tools and cloned handles in one application share the pool and limiter.
    pub fn wiki_transport(&self) -> &crate::wiki::client::ReqwestWikiTransport {
        self.wiki.get_or_init(|| {
            crate::wiki::client::ReqwestWikiTransport::with_image_limit(
                &self.config().network,
                self.config().max_image_bytes,
            )
        })
    }

    /// One generation snapshot for a complete tool call.
    pub fn snapshot(&self) -> std::sync::Arc<crate::app::DataView> {
        self.data.snapshot()
    }

    /// Cooperative-cancellation snapshot resolution for bounded workers.
    pub(crate) fn snapshot_cancellable(
        &self,
    ) -> Result<std::sync::Arc<crate::app::DataView>, String> {
        self.data.snapshot_cancellable()
    }

    /// Static sync target for excel (missing-data message wording).
    pub fn excel_path(&self) -> std::path::PathBuf {
        self.data.config().excel_path.clone()
    }

    /// Startup config (images switches for the artwork backend).
    pub fn config(&self) -> &crate::config::RuntimeConfig {
        self.data.config()
    }

    /// Static sync target for zh_CN-levels.
    pub fn levels_path(&self) -> std::path::PathBuf {
        self.data.config().levels_path.clone()
    }

    /// Static configured story zip path (missing-data message wording).
    pub fn storyjson_path(&self) -> std::path::PathBuf {
        self.data.config().storyjson_zip.clone()
    }
}

pub(crate) const QUERY_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) fn query_slots_for(tool: &str, scan_heavy: bool) -> &'static Semaphore {
    static POINTS: Semaphore = Semaphore::const_new(4);
    static SEARCHES: Semaphore = Semaphore::const_new(1);
    static STORIES: Semaphore = Semaphore::const_new(2);
    match tool {
        "search" => &SEARCHES,
        "search_stories" | "find_character_appearances" | "find_speakers_in" => &STORIES,
        // Indexed SQLite/warm lookups and small paginated reads use point slots;
        // cold level scans and whole-event story reads use scan-queue isolation.
        "get_enemy_appearances" | "read_activity" | "list_stories" if scan_heavy => &STORIES,
        _ => &POINTS,
    }
}

fn query_slots(tool: &str, args: &Value) -> &'static Semaphore {
    let whole_event_scan = match tool {
        "read_activity" => args.get("page").is_none(),
        "list_stories" => args
            .get("include_summaries")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        _ => false,
    };
    query_slots_for(tool, whole_event_scan)
}

pub(crate) struct CancelOnDrop(pub(crate) Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Resolve one generation snapshot for a tool call and recheck cancellation
/// immediately after cold admission so expired callers do not start domain work.
pub(super) fn snapshot_for_tool(
    app: &AppHandle,
) -> Result<Arc<crate::domain::view::DataView>, String> {
    app.snapshot_cancellable()
}

/// Keep final `DataView` destruction (parsed dataset caches, DB/ZIP handles)
/// off the async transport executor if a queued request times out or
/// disconnects while holding the last `Arc<DataView>` of an older generation.
/// Non-final owners simply decrement the reference count without enqueueing
/// any blocking-pool work.
struct OffloadDrop<T: Send + Sync + 'static>(Option<Arc<T>>);

impl<T: Send + Sync + 'static> Drop for OffloadDrop<T> {
    fn drop(&mut self) {
        if let Some(arc) = self.0.take() {
            if let Some(inner) = Arc::into_inner(arc) {
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    drop(handle.spawn_blocking(move || drop(inner)));
                }
            }
        }
    }
}

/// Resolve `app.snapshot()` off the async transport thread inside the query
/// deadline, compute routing state once from that single snapshot, and run
/// `query` with the same resolved `DataView` and routing state.
pub(crate) async fn blocking_dispatch_with_snapshot<R: Send + 'static>(
    app: AppHandle,
    choose_slots: fn(&crate::domain::view::DataView) -> Result<(&'static Semaphore, R), String>,
    query: impl FnOnce(Arc<crate::domain::view::DataView>, R) -> DispatchResult + Send + 'static,
) -> DispatchResult {
    static SNAPSHOT_SLOTS: Semaphore = Semaphore::const_new(2);
    tokio::time::timeout(QUERY_TIMEOUT, async {
        let token = Arc::new(AtomicBool::new(false));
        let _cancel = CancelOnDrop(Arc::clone(&token));
        let (mut view, slots, route) = {
            let snap_permit = SNAPSHOT_SLOTS
                .acquire()
                .await
                .expect("snapshot semaphore remains open");
            let app = app.clone();
            let token = Arc::clone(&token);
            match tokio::task::spawn_blocking(move || {
                let _snap_permit = snap_permit;
                let _scope = crate::text::cancellation::Scope::enter(token);
                let view = app.snapshot_cancellable()?;
                let (slots, route) = choose_slots(&view).map_err(SnapshotRouteError::Route)?;
                Ok::<_, SnapshotRouteError>((OffloadDrop(Some(view)), slots, route))
            })
            .await
            {
                Ok(Ok(triple)) => triple,
                Ok(Err(SnapshotRouteError::Cancelled(error))) => {
                    return DispatchResult::RpcError(-32603, error);
                }
                Ok(Err(SnapshotRouteError::Route(text))) => {
                    return DispatchResult::Outcome(output::ToolOutcome::text(text));
                }
                Err(error) => {
                    return DispatchResult::RpcError(
                        -32603,
                        format!("Snapshot worker failed: {error}"),
                    );
                }
            }
        };
        let permit = slots.acquire().await.expect("query semaphore remains open");
        let view = view.0.take().expect("view retained until permit acquired");
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let _scope = crate::text::cancellation::Scope::enter(token);
            if let Err(error) = crate::text::cancellation::check() {
                return DispatchResult::RpcError(-32603, error);
            }
            query(view, route)
        })
        .await
        .unwrap_or_else(|e| DispatchResult::RpcError(-32603, format!("Query worker failed: {e}")))
    })
    .await
    .unwrap_or_else(|_| {
        DispatchResult::RpcError(
            -32000,
            format!("Query timed out after {} seconds", QUERY_TIMEOUT.as_secs()),
        )
    })
}

enum SnapshotRouteError {
    Cancelled(String),
    Route(String),
}

impl From<String> for SnapshotRouteError {
    fn from(value: String) -> Self {
        Self::Cancelled(value)
    }
}

/// Bound queueing and execution together. The waiter owns cancellation, but
/// the worker keeps the permit until it actually stops (including on drop).
async fn blocking_dispatch(
    slots: &'static Semaphore,
    query: impl FnOnce() -> DispatchResult + Send + 'static,
) -> DispatchResult {
    tokio::time::timeout(QUERY_TIMEOUT, async {
        let permit = slots.acquire().await.expect("query semaphore remains open");
        let token = Arc::new(AtomicBool::new(false));
        let _cancel = CancelOnDrop(Arc::clone(&token));
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let _scope = crate::text::cancellation::Scope::enter(token);
            // A queued blocking job may start after its caller has gone away.
            if let Err(error) = crate::text::cancellation::check() {
                return DispatchResult::RpcError(-32603, error);
            }
            query()
        })
        .await
        .unwrap_or_else(|e| DispatchResult::RpcError(-32603, format!("Query worker failed: {e}")))
    })
    .await
    .unwrap_or_else(|_| {
        DispatchResult::RpcError(
            -32000,
            format!("Query timed out after {} seconds", QUERY_TIMEOUT.as_secs()),
        )
    })
}

/// Embed a tool declaration and wrap a synchronous dispatcher into the
/// boxed-future slot. Clones arguments only after acquiring a query slot; each
/// dispatcher validates arguments first and then resolves a single snapshot via
/// `snapshot_for_tool`.
macro_rules! tool {
    ($name:literal, $dispatch:path) => {
        ToolEntry {
            name: $name,
            declaration: serde_json::from_str(include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/src/tools/schemas/",
                $name,
                ".tool.json"
            )))
            .expect(concat!("embedded declaration parses: ", $name)),
            dispatch: |app, args| {
                Box::pin(async move {
                    tokio::time::timeout(QUERY_TIMEOUT, async {
                        let permit = query_slots($name, args)
                            .acquire()
                            .await
                            .expect("query semaphore remains open");
                        let token = Arc::new(AtomicBool::new(false));
                        let _cancel = CancelOnDrop(Arc::clone(&token));
                        let app = app.clone();
                        let args = args.clone();
                        tokio::task::spawn_blocking(move || {
                            let _permit = permit;
                            let _scope = crate::text::cancellation::Scope::enter(token);
                            if let Err(error) = crate::text::cancellation::check() {
                                return DispatchResult::RpcError(-32603, error);
                            }
                            $dispatch(&app, &args)
                        })
                        .await
                        .unwrap_or_else(|e| {
                            DispatchResult::RpcError(-32603, format!("Query worker failed: {e}"))
                        })
                    })
                    .await
                    .unwrap_or_else(|_| {
                        DispatchResult::RpcError(
                            -32000,
                            format!("Query timed out after {} seconds", QUERY_TIMEOUT.as_secs()),
                        )
                    })
                })
            },
        }
    };
}

/// Same declaration embedding, but `$dispatch` already returns the boxed
/// future itself (async Wiki dispatchers).
macro_rules! tool_async {
    ($name:literal, $dispatch:path) => {
        ToolEntry {
            name: $name,
            declaration: serde_json::from_str(include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/src/tools/schemas/",
                $name,
                ".tool.json"
            )))
            .expect(concat!("embedded declaration parses: ", $name)),
            dispatch: $dispatch,
        }
    };
}

/// The full tool surface: `operator_artwork` is registered only when
/// IMAGES_ENABLED (26 tools with images and 25 without).
pub fn registry() -> Vec<ToolEntry> {
    registry_for(true)
}

pub fn registry_for(images_enabled: bool) -> Vec<ToolEntry> {
    let mut tools = vec![
        // Oracle tools/list order: the two Wiki tools register FIRST (TS
        // server.ts registers prts tools before gamedata/story/artwork).
        tool_async!("search_prts", wiki_tools::search_prts),
        tool_async!("prts_page", wiki_tools::prts_page),
        tool!(
            "get_operator_archives",
            gamedata_tools::get_operator_archives
        ),
        tool!(
            "get_operator_voicelines",
            gamedata_tools::get_operator_voicelines
        ),
        tool!(
            "get_operator_basic_info",
            gamedata_tools::get_operator_basic_info
        ),
        tool!("list_enemies", gamedata_tools::list_enemies),
        tool!("get_enemy_info", gamedata_tools::get_enemy_info),
        tool!("get_stage_enemies", gamedata_tools::get_stage_enemies),
        tool_async!(
            "get_enemy_appearances",
            gamedata_tools::get_enemy_appearances
        ),
        tool!("list_stages", gamedata_tools::list_stages),
        tool!("get_stage_info", gamedata_tools::get_stage_info),
        tool!("list_items", gamedata_tools::list_items),
        tool!("get_item_info", gamedata_tools::get_item_info),
        tool!("search", gamedata_tools::search),
        tool!("list_story_events", story_tools::list_story_events),
        tool!("list_stories", story_tools::list_stories),
        tool!("get_story_summary", story_tools::get_story_summary),
        tool!("read_story", story_tools::read_story),
        tool!("read_activity", story_tools::read_activity),
        tool!("search_stories", story_tools::search_stories),
        tool!("get_operator_memoirs", story_tools::get_operator_memoirs),
        tool!(
            "find_character_appearances",
            story_tools::find_character_appearances
        ),
        tool!("find_speakers_in", story_tools::find_speakers_in),
        tool!("list_modes", mode_tools::list_modes),
        tool!("get_mode_entry", mode_tools::get_mode_entry),
    ];
    if images_enabled {
        tools.push(tool_async!(
            "operator_artwork",
            artwork_tools::operator_artwork
        ));
    }
    tools
}

#[cfg(test)]
mod client_ownership_tests {
    use super::AppHandle;

    #[test]
    fn clones_share_a_client_but_distinct_applications_do_not() {
        let config = crate::config::RuntimeConfig::from_lookup(|_| None);
        let first = AppHandle::from_config(&config);
        let clone = first.clone();
        let second = AppHandle::from_config(&config);
        assert!(std::ptr::eq(first.wiki_transport(), clone.wiki_transport()));
        assert!(!std::ptr::eq(
            first.wiki_transport(),
            second.wiki_transport()
        ));
    }
}

#[cfg(test)]
mod query_tests {
    use super::*;
    use crate::text::cancellation;
    use tokio::sync::Notify;

    #[tokio::test]
    async fn json_search_timeout_and_drop_cancel_worker_and_restore_permit() {
        static STARTED: Notify = Notify::const_new();
        static CANCELLED: Notify = Notify::const_new();

        fn scan(app: &AppHandle, _: &Value) -> DispatchResult {
            assert_eq!(app.config().data_backend, crate::config::DataBackend::Json);
            assert!(cancellation::current().is_some());
            STARTED.notify_one();
            let start = std::time::Instant::now();
            while cancellation::check().is_ok() {
                assert!(
                    start.elapsed() < Duration::from_secs(5),
                    "worker was not cancelled"
                );
                std::thread::sleep(Duration::from_millis(1));
            }
            CANCELLED.notify_one();
            DispatchResult::Outcome(output::ToolOutcome::text("stopped"))
        }

        let config = crate::config::RuntimeConfig::from_lookup(|key| {
            (key == "PRTS_DATA_BACKEND").then(|| "json".into())
        });
        let app = AppHandle::from_config(&config);
        let tool = tool!("search", scan);
        for drop_client in [false, true] {
            let handle = app.clone();
            let task = tokio::spawn(async move { (tool.dispatch)(&handle, &Value::Null).await });
            tokio::time::timeout(Duration::from_secs(5), STARTED.notified())
                .await
                .unwrap();
            let slots = query_slots("search", &Value::Null);
            assert_eq!(slots.available_permits(), 0);
            if drop_client {
                task.abort();
                assert!(matches!(task.await, Err(e) if e.is_cancelled()));
            } else {
                tokio::time::pause();
                tokio::time::advance(QUERY_TIMEOUT + Duration::from_secs(1)).await;
                assert!(
                    matches!(task.await, Ok(DispatchResult::RpcError(-32000, message)) if message.contains("timed out"))
                );
                tokio::time::resume();
            }
            tokio::time::timeout(Duration::from_secs(5), async {
                CANCELLED.notified().await;
                drop(slots.acquire().await.unwrap());
            })
            .await
            .unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn deadline_includes_waiting_for_a_permit() {
        static SLOTS: Semaphore = Semaphore::const_new(1);
        let permit = SLOTS.acquire().await.unwrap();
        let result = blocking_dispatch(&SLOTS, || panic!("expired work started")).await;
        assert!(matches!(result, DispatchResult::RpcError(-32000, _)));
        drop(permit);
        assert_eq!(SLOTS.available_permits(), 1);
    }

    #[test]
    fn enemy_appearances_isolates_only_json_fallback() {
        assert!(std::ptr::eq(
            query_slots_for("get_enemy_appearances", false),
            query_slots_for("get_operator_basic_info", false)
        ));
        assert!(std::ptr::eq(
            query_slots_for("get_enemy_appearances", true),
            query_slots_for("search_stories", true)
        ));
    }

    #[test]
    fn snapshot_for_tool_rejects_already_cancelled_request() {
        let config = crate::config::RuntimeConfig::from_lookup(|key| {
            (key == "PRTS_DATA_BACKEND").then(|| "json".into())
        });
        let app = AppHandle::from_config(&config);
        let token = Arc::new(AtomicBool::new(true));
        let _scope = crate::text::cancellation::Scope::enter(token);
        let result = snapshot_for_tool(&app);
        assert!(result.is_err());
    }
}
