//! Story full-text search — port of TS `data/storySearch.ts`.
//!
//! The index belongs to the DATASET, not a session: one global cache keyed
//! by the story zip's stat descriptor. A package swap changes the
//! descriptor, so the next call rebuilds ONCE and the old index releases
//! with its last reader (docs/03 索引属于数据集; docs/07 换包重新构建一次并可
//! 释放旧索引). The build holds the cache mutex, giving single-flight for
//! free — concurrent callers share one rebuild.

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};

use super::packed_lines::PackedLines;
use super::reader::{
    format_line_parts, is_memoir_event, load_event_table_for_index, py_repr, read_story_for_index,
    StoryReadError,
};
use crate::domain::datasets::Datasets;
use crate::domain::view::DataView;
use crate::storage::ZipStore;
use crate::text::cancellation;

pub struct StorySearchChapter {
    pub event_id: String,
    pub story_key: String,
    pub story_code: String,
    pub story_name: String,
    pub lines: PackedLines,
}

pub struct StorySearchIndex {
    pub event_ids: HashSet<String>,
    pub chapters: Vec<StorySearchChapter>,
}

impl StorySearchIndex {
    /// Visit every chapter/line pair in corpus order without a duplicate index.
    pub fn records(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.chapters
            .iter()
            .enumerate()
            .flat_map(|(chapter, data)| (0..data.lines.len()).map(move |line| (chapter, line)))
    }
}

const STORY_INDEX_WAIT_POLL: Duration = Duration::from_millis(20);

#[derive(Default)]
struct SharedIndex {
    current: Option<(String, Arc<StorySearchIndex>)>,
    /// Per-`DataState` high-water generation marks so independent `DataState`
    /// instances hitting the shared index cannot erase another lineage's
    /// generation monotonicity guard.
    lineage_watermarks: std::collections::HashMap<u64, u64>,
    builds: u64,
    building: bool,
    building_identity: Option<String>,
}

impl SharedIndex {
    fn is_stale_lineage(&self, lineage: Option<(u64, u64)>) -> bool {
        lineage.is_some_and(|(state_id, gen)| {
            state_id != 0
                && self
                    .lineage_watermarks
                    .get(&state_id)
                    .is_some_and(|&watermark| gen < watermark)
        })
    }

    fn record_lineage(&mut self, lineage: Option<(u64, u64)>) {
        if let Some((state_id, gen)) = lineage {
            if state_id != 0 {
                let entry = self.lineage_watermarks.entry(state_id).or_insert(0);
                *entry = (*entry).max(gen);
            }
        }
    }
}

#[derive(Default)]
struct SharedIndexCache {
    state: Mutex<SharedIndex>,
    ready: Condvar,
}

struct StoryBuildGuard<'a> {
    cache: &'a SharedIndexCache,
    done: bool,
}

impl Drop for StoryBuildGuard<'_> {
    fn drop(&mut self) {
        if !self.done {
            if let Ok(mut state) = self.cache.state.lock() {
                state.building = false;
                state.building_identity = None;
            }
            self.cache.ready.notify_all();
        }
    }
}

static INDEX_CACHE: OnceLock<SharedIndexCache> = OnceLock::new();

type JobManifestEntry = (String, String, String, String);

struct PartialStoryIndex {
    identity: String,
    /// Exact job manifest `(event_id, story_key, story_code, story_name)` for
    /// this build. If an optional supplement appears/disappears across retries,
    /// the checkpoint is discarded instead of publishing mismatched ordinals.
    manifest: Vec<JobManifestEntry>,
    /// `Some(chapter)` for parsed chapters and `None` for deterministic
    /// permanent skips (`not found` / `JSON parse failure`) in the same pinned
    /// archive; transient I/O errors are left absent so they are retried.
    completed: std::collections::BTreeMap<usize, Option<StorySearchChapter>>,
}

type PartialStoryIndexSlot = Mutex<Option<PartialStoryIndex>>;

fn cache() -> &'static SharedIndexCache {
    INDEX_CACHE.get_or_init(SharedIndexCache::default)
}

/// `zip:{path}:{size}:{mtime_ns}` — the TS ZipStore descriptor.
pub fn zip_descriptor(zip_path: &Path) -> Option<String> {
    let meta = std::fs::metadata(zip_path).ok()?;
    // mtime seconds + nanoseconds concatenated — the TS `${stat.mtimeNs}`
    // analogue sufficient for change detection.
    #[cfg(unix)]
    let mtime_ns = {
        use std::os::unix::fs::MetadataExt;
        format!("{}{}", meta.mtime(), meta.mtime_nsec())
    };
    #[cfg(windows)]
    let mtime_ns = {
        use std::os::windows::fs::MetadataExt;
        meta.last_write_time().to_string()
    };
    Some(format!(
        "zip:{}:{}:{}",
        zip_path.display(),
        meta.len(),
        mtime_ns
    ))
}

/// Total index builds since process start (diagnostics/bench evidence).
pub fn index_build_count() -> u64 {
    cache().state.lock().expect("story index lock").builds
}

/// Remove retired `DataState` lineage watermark once the `DataState` and all
/// of its outstanding snapshots have dropped.
pub(crate) fn retire_lineage(state_id: u64) {
    if let Ok(mut guard) = cache().state.lock() {
        guard.lineage_watermarks.remove(&state_id);
    }
}

/// The shared index: cached by opened archive identity, rebuilt once per archive generation.
pub fn story_search_index(
    zip_path: &Path,
    store: &ZipStore,
) -> Result<Arc<StorySearchIndex>, String> {
    story_search_index_with_datasets(zip_path, store, None)
}

/// Generation-scoped index builder: resumable checkpoint state lives inside
/// `datasets` (attached to the owning `DataView`) so it is automatically
/// released whenever the generation expires or switches to SQLite.
pub(crate) fn story_search_index_with_datasets(
    _zip_path: &Path,
    store: &ZipStore,
    datasets: Option<&Datasets>,
) -> Result<Arc<StorySearchIndex>, String> {
    const SLOT: &str = "story_search:story_search_index";
    const PARTIAL_SLOT: &str = "story_search:partial_index";
    let cache = cache();
    cancellation::check()?;
    let Some(identity_key) = store.opened_identity()? else {
        // Without a verified file identity, never touch shared cache state or
        // resumable checkpoints; serve via a private build instead.
        return Ok(Arc::new(build_story_search_index_resumable(
            store, None, None,
        )?));
    };
    let snapshot_lineage = datasets.map(Datasets::lineage);
    // Probe on-disk identity outside the process-global index mutex so slow
    // storage never blocks other waiters or publishers on the mutex.
    let mut build_superseded = store.is_superseded();
    let mut claimed_slot = false;
    {
        let mut guard = cache.state.lock().expect("story index lock");
        loop {
            cancellation::check()?;
            let hit = guard.current.as_ref().and_then(|(descriptor, index)| {
                (descriptor == &identity_key).then(|| Arc::clone(index))
            });
            if let Some(index) = hit {
                guard.record_lineage(snapshot_lineage);
                crate::diagnostics::record_hit(SLOT);
                crate::diagnostics::record_loaded(SLOT, index.chapters.len() as u64);
                drop(guard);
                // Release any redundant checkpoint in this generation for the
                // same archive now that the process-global index is published
                // (e.g., finished by another DataState). Preserve checkpoints
                // belonging to a different archive identity.
                if let Some(ds) = datasets {
                    if let Some(slot) = ds.get_state::<PartialStoryIndexSlot>(PARTIAL_SLOT) {
                        let mut partial = slot.lock().expect("partial story index lock");
                        if partial
                            .as_ref()
                            .is_some_and(|entry| entry.identity == identity_key)
                        {
                            *partial = None;
                        }
                    }
                }
                return Ok(index);
            }
            // If another request is already building the exact same archive
            // identity (e.g. a newer DataView generation after a JSON gamedata
            // swap that left the story ZIP unchanged), wait for its single-
            // flight result instead of duplicating a private full build.
            if guard.building && guard.building_identity.as_deref() == Some(identity_key.as_str()) {
                let (next, _) = cache
                    .ready
                    .wait_timeout(guard, STORY_INDEX_WAIT_POLL)
                    .expect("story index lock");
                guard = next;
                continue;
            }
            // A delayed reader holding an older snapshot generation from the
            // SAME DataState lineage (e.g., a bundled story ZIP after switching
            // to a downloaded ZIP at another path) must never evict or
            // overwrite a newer generation's index. Independent DataState
            // instances keep separate lineages so they do not suppress each
            // other's index caching or resumable checkpoints.
            if guard.is_stale_lineage(snapshot_lineage) {
                build_superseded = true;
            }
            if build_superseded {
                break;
            }
            if !guard.building {
                guard.building = true;
                guard.building_identity = Some(identity_key.clone());
                claimed_slot = true;
                break;
            }
            let (next, _) = cache
                .ready
                .wait_timeout(guard, STORY_INDEX_WAIT_POLL)
                .expect("story index lock");
            guard = next;
        }
    }
    if !claimed_slot {
        cancellation::check()?;
        // Superseded readers never touch the shared PartialStoryIndexSlot so
        // they cannot discard or overwrite the active archive's checkpoint.
        return Ok(Arc::new(build_story_search_index_resumable(
            store, None, None,
        )?));
    }
    let mut build_guard = StoryBuildGuard { cache, done: false };
    let superseded_after_wait = store.is_superseded();
    // Recheck cancellation after the unlocked filesystem probe BEFORE mutating
    // cache ownership or evicting the current index.
    cancellation::check()?;
    if superseded_after_wait {
        // Archive was replaced while we waited for the single-flight slot:
        // release the build slot cleanly via `build_guard` without evicting
        // the active index, then run a private superseded build.
        drop(build_guard);
        return Ok(Arc::new(build_story_search_index_resumable(
            store, None, None,
        )?));
    }
    let mut superseded_before_evict = false;
    {
        let mut guard = cache.state.lock().expect("story index lock");
        cancellation::check()?;
        // Recheck lineage under the eviction lock in case a newer generation
        // hit the cache and advanced its watermark during the unlocked
        // filesystem supersession probe above.
        if guard.is_stale_lineage(snapshot_lineage) {
            superseded_before_evict = true;
        } else {
            // Reserve the newer lineage watermark BEFORE starting interruptible
            // work so a delayed older-generation reader cannot publish an
            // obsolete index if this rebuild is interrupted and resumes later.
            guard.record_lineage(snapshot_lineage);
            // Evict any obsolete generation's index before starting a
            // potentially interrupted rebuild so we never retain both an old
            // complete index and a new partial checkpoint simultaneously, and
            // mark the slot unloaded until the rebuild succeeds.
            if guard.current.take().is_some() {
                crate::diagnostics::record_load_failed(SLOT);
            }
            crate::diagnostics::record_miss(SLOT);
        }
    }
    if superseded_before_evict {
        drop(build_guard);
        return Ok(Arc::new(build_story_search_index_resumable(
            store, None, None,
        )?));
    }
    let partial_slot =
        datasets.map(|ds| ds.get_or_init_state::<PartialStoryIndexSlot>(PARTIAL_SLOT));
    let index = Arc::new(build_story_search_index_resumable(
        store,
        Some(identity_key.as_str()),
        partial_slot.as_deref(),
    )?);
    // Check supersession outside the index mutex before publishing.
    let superseded_after = store.is_superseded();
    {
        let mut guard = cache.state.lock().expect("story index lock");
        guard.builds += 1;
        let stale_generation = guard.is_stale_lineage(snapshot_lineage);
        if !superseded_after && !stale_generation {
            guard.record_lineage(snapshot_lineage);
            crate::diagnostics::record_loaded(SLOT, index.chapters.len() as u64);
            guard.current = Some((identity_key, Arc::clone(&index)));
        }
        guard.building = false;
        guard.building_identity = None;
        build_guard.done = true;
    }
    cache.ready.notify_all();
    Ok(index)
}

fn build_story_search_index_resumable(
    store: &ZipStore,
    descriptor: Option<&str>,
    partial_slot: Option<&PartialStoryIndexSlot>,
) -> Result<StorySearchIndex, String> {
    if let Some(slot) = partial_slot {
        let mut partial = slot.lock().expect("partial story index lock");
        let stale = partial
            .as_ref()
            .is_some_and(|entry| descriptor.is_none_or(|key| entry.identity != key));
        if stale {
            *partial = None;
        }
    }
    let table = load_event_table_for_index(store)?;
    let mut event_ids = HashSet::new();
    let mut jobs = Vec::new();

    for (ev_id, entry) in table.iter() {
        let Some(datas) = entry
            .get("infoUnlockDatas")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
        else {
            continue;
        };
        if datas.is_empty() {
            continue;
        }
        // Only NONE entries that are operator memoirs join the corpus.
        let entry_type = entry
            .get("entryType")
            .and_then(Value::as_str)
            .unwrap_or("NONE");
        if entry_type == "NONE" && !is_memoir_event(ev_id) {
            continue;
        }
        event_ids.insert(ev_id.clone());
        let mut sorted: Vec<&Value> = datas.iter().collect();
        sorted.sort_by(|a, b| {
            let sa = a.get("storySort").and_then(Value::as_f64).unwrap_or(0.0);
            let sb = b.get("storySort").and_then(Value::as_f64).unwrap_or(0.0);
            sa.partial_cmp(&sb).unwrap_or(std::cmp::Ordering::Equal)
        });
        for d in sorted {
            let story_txt = d.get("storyTxt").and_then(Value::as_str).unwrap_or("");
            if story_txt.is_empty() {
                continue;
            }
            jobs.push((ev_id.as_str(), story_txt, d));
        }
    }
    let chapters = load_index_chapters(store, &jobs, descriptor, partial_slot)?;
    Ok(StorySearchIndex {
        event_ids,
        chapters,
    })
}

type ChapterJob<'a> = (&'a str, &'a str, &'a Value);

fn job_manifest(jobs: &[ChapterJob<'_>]) -> Vec<JobManifestEntry> {
    jobs.iter()
        .map(|(event_id, story_key, data)| {
            (
                (*event_id).to_owned(),
                (*story_key).to_owned(),
                data.get("storyCode")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                data.get("storyName")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            )
        })
        .collect()
}

/// At most four readers share serialized ZIP access, then parse independently.
/// Ordinals restore the exact oracle order, including which failure surfaces.
/// When a generation-scoped `partial_slot` and archive identity are provided,
/// completed chapters are kept in generation-private resumable state across
/// timeouts without publishing an incomplete index.
fn load_index_chapters(
    store: &ZipStore,
    jobs: &[ChapterJob<'_>],
    identity: Option<&str>,
    partial_slot: Option<&PartialStoryIndexSlot>,
) -> Result<Vec<StorySearchChapter>, String> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let manifest = if identity.is_some() && partial_slot.is_some() {
        Some(job_manifest(jobs))
    } else {
        None
    };
    let mut completed_map = identity
        .zip(partial_slot)
        .and_then(|(key, slot)| {
            let expected = manifest.as_ref()?;
            let mut partial = slot.lock().expect("partial story index lock");
            partial
                .take()
                .filter(|entry| entry.identity == key && &entry.manifest == expected)
                .map(|entry| entry.completed)
        })
        .unwrap_or_default();
    let remaining: Vec<usize> = (0..jobs.len())
        .filter(|ordinal| !completed_map.contains_key(ordinal))
        .collect();
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(4)
        .min(remaining.len());
    let next = AtomicUsize::new(0);
    let first_permanent_idx = AtomicUsize::new(usize::MAX);
    let token = cancellation::current();
    let mut results = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let _scope = token.clone().map(cancellation::Scope::enter);
                    let mut completed = Vec::new();
                    while cancellation::check().is_ok() {
                        let stop_at = first_permanent_idx.load(Ordering::Acquire);
                        if next.load(Ordering::Relaxed) >= stop_at {
                            break;
                        }
                        let idx = next.fetch_add(1, Ordering::Relaxed);
                        if idx >= first_permanent_idx.load(Ordering::Acquire) {
                            break;
                        }
                        let Some(&ordinal) = remaining.get(idx) else {
                            break;
                        };
                        let (event_id, story_key, data) = jobs[ordinal];
                        let result = read_story_for_index(store, story_key).map(|maybe| {
                            maybe.map(|chapter| StorySearchChapter {
                                event_id: event_id.to_owned(),
                                story_key: story_key.to_owned(),
                                story_code: data
                                    .get("storyCode")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_owned(),
                                story_name: data
                                    .get("storyName")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_owned(),
                                lines: PackedLines::new(chapter.lines),
                            })
                        });
                        if matches!(result, Err(StoryReadError::Permanent(_))) {
                            first_permanent_idx.fetch_min(idx, Ordering::AcqRel);
                        }
                        completed.push((ordinal, result));
                    }
                    completed
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().expect("story index reader panicked"))
            .collect::<Vec<_>>()
    });
    results.sort_unstable_by_key(|(ordinal, _)| *ordinal);
    let mut first_error: Option<String> = None;
    let mut has_permanent_error = false;
    for (ordinal, result) in results {
        match result {
            Ok(maybe_chapter) => {
                completed_map.insert(ordinal, maybe_chapter);
            }
            Err(StoryReadError::Permanent(message)) => {
                has_permanent_error = true;
                if first_error.is_none() {
                    first_error = Some(message);
                }
            }
            Err(StoryReadError::Retryable(message)) => {
                if first_error.is_none() {
                    first_error = Some(message);
                }
            }
        }
    }
    // Preserve parsed chapters and deterministic skips across timeout
    // cancellation or retryable I/O errors, keyed to the opened archive
    // identity and job manifest inside the owning generation's `Datasets`.
    // Never retain partial checkpoints after permanent archive integrity
    // failures (bad CRC, damaged header, oversized entry) since retrying the
    // same immutable archive cannot succeed.
    let save_partial =
        |completed_map: std::collections::BTreeMap<usize, Option<StorySearchChapter>>| {
            if store.is_superseded() {
                return;
            }
            if let (Some(key), Some(slot), Some(manifest)) = (identity, partial_slot, manifest) {
                if !completed_map.is_empty() {
                    *slot.lock().expect("partial story index lock") = Some(PartialStoryIndex {
                        identity: key.to_owned(),
                        manifest,
                        completed: completed_map,
                    });
                }
            }
        };
    if has_permanent_error {
        if let Some(slot) = partial_slot {
            *slot.lock().expect("partial story index lock") = None;
        }
        return Err(first_error.expect("permanent error message present"));
    }
    if let Err(error) = cancellation::check() {
        save_partial(completed_map);
        return Err(error);
    }
    if let Some(error) = first_error {
        save_partial(completed_map);
        return Err(error);
    }
    Ok(completed_map.into_values().flatten().collect())
}

const VALID_LINE_TYPES: [&str; 3] = ["dialog", "narration", "choice"];

/// `buildStorySearchFromStore`: Err carries the exact message text.
pub fn build_story_search(
    zip_path: &Path,
    pattern: &str,
    character: Option<&str>,
    line_type: Option<&str>,
    context_lines: i64,
    max_results: i64,
    event_id: Option<&str>,
) -> Result<Value, String> {
    let store = ZipStore::new(zip_path);
    build_story_search_from_store(
        &store,
        pattern,
        character,
        line_type,
        context_lines,
        max_results,
        event_id,
    )
}

pub(crate) fn build_story_search_for_view(
    view: &DataView,
    pattern: &str,
    character: Option<&str>,
    line_type: Option<&str>,
    context_lines: i64,
    max_results: i64,
    event_id: Option<&str>,
) -> Result<Value, String> {
    let store = view
        .story_store()
        .ok_or_else(|| "剧情数据不可用。".to_string())?;
    build_story_search_inner(
        &store,
        Some(&view.datasets),
        StorySearchArgs {
            pattern,
            character,
            line_type,
            context_lines,
            max_results,
            event_id,
        },
    )
}

pub(crate) fn build_story_search_from_store(
    store: &ZipStore,
    pattern: &str,
    character: Option<&str>,
    line_type: Option<&str>,
    context_lines: i64,
    max_results: i64,
    event_id: Option<&str>,
) -> Result<Value, String> {
    build_story_search_inner(
        store,
        None,
        StorySearchArgs {
            pattern,
            character,
            line_type,
            context_lines,
            max_results,
            event_id,
        },
    )
}

struct StorySearchArgs<'a> {
    pattern: &'a str,
    character: Option<&'a str>,
    line_type: Option<&'a str>,
    context_lines: i64,
    max_results: i64,
    event_id: Option<&'a str>,
}

fn build_story_search_inner(
    store: &ZipStore,
    datasets: Option<&Datasets>,
    args: StorySearchArgs<'_>,
) -> Result<Value, String> {
    let StorySearchArgs {
        pattern,
        character,
        line_type,
        context_lines,
        max_results,
        event_id,
    } = args;
    let zip_path = store.zip_path();
    if max_results < 1 {
        return Err("max_results 必须 >= 1。".to_string());
    }
    if max_results > 100 {
        return Err("max_results 必须 <= 100。".to_string());
    }
    if context_lines < 0 {
        return Err("context_lines 必须 >= 0。".to_string());
    }
    if context_lines > 5 {
        return Err("context_lines 必须 <= 5。".to_string());
    }
    let regex = crate::text::regex_compat::JsRegex::compile(pattern)
        .map_err(|e| format!("正则表达式无效：{e}"))?;

    if let Some(line_type) = line_type {
        // Sorted valid set, joined with ", " — matches TS Set iteration.
        if !VALID_LINE_TYPES.contains(&line_type) {
            // TS Array.from(Set).sort() — alphabetical valid-set listing.
            let mut valid: Vec<&str> = VALID_LINE_TYPES.to_vec();
            valid.sort_unstable();
            let valid = valid.join(", ");
            return Err(format!(
                "无效的 line_type：{}，可选值：{valid}",
                py_repr(Some(line_type))
            ));
        }
    }

    if let Some(db) = store.database_handle()? {
        if db.derived_ready() {
            return super::sqlite_search::search(
                &db,
                pattern,
                &regex,
                character,
                line_type,
                context_lines,
                max_results,
                event_id,
            );
        }
    }
    let index = story_search_index_with_datasets(zip_path, store, datasets)
        .map_err(|e| format!("读取剧情数据索引失败：{e}"))?;

    if let Some(event_id) = event_id {
        if !index.event_ids.contains(event_id) {
            return Err(format!("未找到匹配的活动：{}。", py_repr(Some(event_id))));
        }
    }

    let mut results: Vec<Value> = Vec::new();
    let character_lower = character.map(str::to_lowercase);
    for (chapter_index, line_index) in index.records() {
        if line_index == 0 {
            cancellation::check()?;
        }
        if results.len() as i64 >= max_results {
            break;
        }
        let chapter = &index.chapters[chapter_index];
        let line = chapter.lines.get(line_index).expect("index owns its lines");
        if let Some(event_id) = event_id {
            if chapter.event_id != event_id {
                continue;
            }
        }
        if let Some(character_lower) = &character_lower {
            let role = line.role.unwrap_or("");
            if line.line_type != "dialog" || role.to_lowercase() != *character_lower {
                continue;
            }
        }
        if let Some(line_type) = line_type {
            if line.line_type != line_type {
                continue;
            }
        }
        if !regex.is_match(line.text)? {
            continue;
        }

        let start = line_index.saturating_sub(context_lines as usize);
        let end = (line_index + context_lines as usize + 1).min(chapter.lines.len());
        let context: Vec<Value> = (start..end)
            .map(|j| {
                let context_line = chapter.lines.get(j).expect("bounded context");
                json!({
                    "text": format_line_parts(context_line.line_type, context_line.role, context_line.text),
                    "is_match": j == line_index,
                })
            })
            .collect();
        results.push(json!({
            "event_id": chapter.event_id,
            "story_key": chapter.story_key,
            "story_code": chapter.story_code,
            "line_number": line_index + 1,
            "context": context,
        }));
    }

    Ok(json!({
        "pattern": pattern,
        "filters": {
            "character": character.map(|c| Value::String(c.to_string())).unwrap_or(Value::Null),
            "line_type": line_type.map(|c| Value::String(c.to_string())).unwrap_or(Value::Null),
            "context_lines": context_lines,
            "event_id": event_id.map(|c| Value::String(c.to_string())).unwrap_or(Value::Null),
        },
        "total": results.len(),
        "results": results,
    }))
}

pub fn render_story_search(data: &Value) -> String {
    let pattern = data["pattern"].as_str().unwrap_or("");
    let results = data["results"].as_array().cloned().unwrap_or_default();
    if results.is_empty() {
        let filters = &data["filters"];
        let mut filter_parts: Vec<String> = Vec::new();
        if let Some(ev) = filters["event_id"].as_str() {
            filter_parts.push(format!("event_id={}", py_repr(Some(ev))));
        }
        if let Some(ch) = filters["character"].as_str() {
            filter_parts.push(format!("character={}", py_repr(Some(ch))));
        }
        if let Some(lt) = filters["line_type"].as_str() {
            filter_parts.push(format!("line_type={}", py_repr(Some(lt))));
        }
        let suffix = if filter_parts.is_empty() {
            String::new()
        } else {
            format!("（过滤条件：{}）", filter_parts.join("。"))
        };
        return format!("未找到匹配 '{pattern}' 的剧情台词。{suffix}");
    }
    let mut parts = vec![format!(
        "# 搜索 \"{}\" 的结果（共 {} 条）",
        pattern,
        data["total"].as_i64().unwrap_or(0)
    )];
    for r in &results {
        let context = r["context"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|item| {
                format!(
                    "{}{}",
                    if item["is_match"].as_bool().unwrap_or(false) {
                        ">>> "
                    } else {
                        "    "
                    },
                    item["text"].as_str().unwrap_or("")
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        parts.push(format!(
            "\n---\n\n[stories/{}/{} L{}]\n{context}",
            r["event_id"].as_str().unwrap_or(""),
            r["story_code"].as_str().unwrap_or(""),
            r["line_number"].as_i64().unwrap_or(0)
        ));
    }
    parts.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn write_story_zip(path: &Path, chapters: &[(&str, &str)]) {
        let file = std::fs::File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        let infos: Vec<Value> = chapters
            .iter()
            .enumerate()
            .map(|(idx, (key, _))| {
                json!({
                    "storyTxt": key,
                    "storyCode": format!("ST-{}", idx + 1),
                    "storyName": format!("Chapter {}", idx + 1),
                    "storySort": idx as i64,
                })
            })
            .collect();
        let review = json!({
            "ev_test": {
                "entryType": "ACTIVITY",
                "name": "Test Event",
                "infoUnlockDatas": infos,
            }
        });
        zip.start_file("zh_CN/gamedata/excel/story_review_table.json", options)
            .unwrap();
        zip.write_all(&serde_json::to_vec(&review).unwrap())
            .unwrap();
        for (key, text) in chapters {
            let entry = format!("zh_CN/gamedata/story/{key}.json");
            let doc = json!({
                "storyList": [
                    { "prop": "name", "attributes": { "name": "Amiya", "content": text } }
                ]
            });
            zip.start_file(entry, options).unwrap();
            zip.write_all(&serde_json::to_vec(&doc).unwrap()).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn partial_story_index_is_generation_scoped_and_validates_job_manifest() {
        let dir = std::env::temp_dir().join(format!("prts-story-partial-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let zip_path = dir.join("story.zip");
        write_story_zip(&zip_path, &[("ch1", "hello one"), ("ch2", "hello two")]);
        let store = ZipStore::new(&zip_path);
        let identity = store.opened_identity().unwrap().unwrap();
        let jobs_full_data = [
            json!({"storyTxt": "ch1", "storyCode": "ST-1", "storyName": "Chapter 1"}),
            json!({"storyTxt": "ch2", "storyCode": "ST-2", "storyName": "Chapter 2"}),
        ];
        let jobs_full: Vec<ChapterJob<'_>> = vec![
            ("ev_test", "ch1", &jobs_full_data[0]),
            ("ev_test", "ch2", &jobs_full_data[1]),
        ];

        // Seed a generation-scoped partial checkpoint inside Datasets.
        let datasets = Arc::new(Datasets::new());
        let slot =
            datasets.get_or_init_state::<PartialStoryIndexSlot>("story_search:partial_index");
        {
            let mut guard = slot.lock().unwrap();
            let mut completed = std::collections::BTreeMap::new();
            completed.insert(
                0,
                Some(StorySearchChapter {
                    event_id: "ev_test".into(),
                    story_key: "ch1".into(),
                    story_code: "ST-1".into(),
                    story_name: "Chapter 1".into(),
                    lines: PackedLines::new(Vec::new()),
                }),
            );
            completed.insert(
                1,
                Some(StorySearchChapter {
                    event_id: "ev_supplement".into(),
                    story_key: "supp".into(),
                    story_code: "SUP-1".into(),
                    story_name: "Supplement".into(),
                    lines: PackedLines::new(Vec::new()),
                }),
            );
            *guard = Some(PartialStoryIndex {
                identity: identity.clone(),
                manifest: vec![
                    (
                        "ev_test".into(),
                        "ch1".into(),
                        "ST-1".into(),
                        "Chapter 1".into(),
                    ),
                    (
                        "ev_supplement".into(),
                        "supp".into(),
                        "SUP-1".into(),
                        "Supplement".into(),
                    ),
                ],
                completed,
            });
        }

        // If the rebuilt job manifest differs (supplement absent), stale checkpoint
        // entries must be discarded rather than published into the result.
        let jobs_without_supp = vec![("ev_test", "ch1", &jobs_full_data[0])];
        let chapters =
            load_index_chapters(&store, &jobs_without_supp, Some(&identity), Some(&slot)).unwrap();
        assert_eq!(chapters.len(), 1);
        assert_eq!(chapters[0].event_id, "ev_test");
        assert_eq!(chapters[0].lines.len(), 1);

        // Seed a matching nonempty checkpoint for `jobs_full`, then cancel before
        // completing chapter 2: the checkpoint must be re-persisted into `slot`,
        // reused on retry, and released when the owning `Datasets` generation drops.
        {
            let mut guard = slot.lock().unwrap();
            let mut completed = std::collections::BTreeMap::new();
            completed.insert(
                0,
                Some(StorySearchChapter {
                    event_id: "ev_test".into(),
                    story_key: "ch1".into(),
                    story_code: "ST-1-CACHED".into(),
                    story_name: "Chapter 1".into(),
                    lines: PackedLines::new(Vec::new()),
                }),
            );
            *guard = Some(PartialStoryIndex {
                identity: identity.clone(),
                manifest: job_manifest(&jobs_full),
                completed,
            });
        }
        let token = Arc::new(AtomicBool::new(true));
        let err = {
            let _scope = cancellation::Scope::enter(Arc::clone(&token));
            load_index_chapters(&store, &jobs_full, Some(&identity), Some(&slot))
        }
        .err()
        .expect("cancelled build should fail");
        assert!(!err.is_empty());
        assert!(
            slot.lock()
                .unwrap()
                .as_ref()
                .is_some_and(|entry| entry.completed.contains_key(&0)),
            "interrupted build must retain completed chapter in generation slot"
        );

        // Retry with cancellation cleared: chapter 0 is reused from the checkpoint
        // while chapter 1 is loaded from the archive.
        token.store(false, Ordering::Relaxed);
        let resumed =
            load_index_chapters(&store, &jobs_full, Some(&identity), Some(&slot)).unwrap();
        assert_eq!(resumed.len(), 2);
        assert_eq!(resumed[0].story_code, "ST-1-CACHED");
        assert_eq!(resumed[1].story_code, "ST-2");
        assert_eq!(resumed[1].lines.len(), 1);

        // Re-seed an interrupted checkpoint and confirm dropping `Datasets` releases it.
        {
            let mut guard = slot.lock().unwrap();
            let mut completed = std::collections::BTreeMap::new();
            completed.insert(
                0,
                Some(StorySearchChapter {
                    event_id: "ev_test".into(),
                    story_key: "ch1".into(),
                    story_code: "ST-1".into(),
                    story_name: "Chapter 1".into(),
                    lines: PackedLines::new(Vec::new()),
                }),
            );
            *guard = Some(PartialStoryIndex {
                identity: identity.clone(),
                manifest: job_manifest(&jobs_full),
                completed,
            });
        }
        let weak_slot = Arc::downgrade(&slot);
        drop(slot);
        drop(datasets);
        assert!(
            weak_slot.upgrade().is_none(),
            "partial index state must be released when owning Datasets generation drops"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    static STORY_INDEX_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn cancelled_story_index_waiter_exits_while_builder_runs() {
        let _test_guard = STORY_INDEX_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::mpsc;
        let dir =
            std::env::temp_dir().join(format!("prts-story-waiter-cancel-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let zip_path = dir.join("story.zip");
        {
            let file = std::fs::File::create(&zip_path).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("story_review_table.json", opts).unwrap();
            std::io::Write::write_all(&mut zip, br#"{}"#).unwrap();
            zip.finish().unwrap();
        }
        let store = Arc::new(ZipStore::new(&zip_path));

        // Hold the single-flight building flag to simulate an active cold build
        // without depending on real ZIP build timing.
        let cache = cache();
        {
            let mut state = cache.state.lock().unwrap();
            while state.building {
                state = cache.ready.wait(state).unwrap();
            }
            state.current = None;
            state.building = true;
        }
        let reset = StoryBuildGuard { cache, done: false };

        let token = Arc::new(AtomicBool::new(false));
        let (waiter_tx, waiter_rx) = mpsc::channel();
        let w_path = zip_path.clone();
        let w_store = Arc::clone(&store);
        let w_token = Arc::clone(&token);
        let waiter = std::thread::spawn(move || {
            let _scope = cancellation::Scope::enter(w_token);
            let res = story_search_index_with_datasets(&w_path, &w_store, None).map(|_| ());
            let _ = waiter_tx.send(res);
        });
        std::thread::sleep(Duration::from_millis(15));
        token.store(true, Ordering::Release);

        // Bounded wait so a regression fails fast instead of hanging CI; always
        // release the builder guard before asserting or joining the waiter.
        let waiter_res = waiter_rx.recv_timeout(Duration::from_secs(2));
        let still_building = cache.state.lock().unwrap().building;
        drop(reset);
        let _ = waiter.join();
        let _ = std::fs::remove_dir_all(&dir);

        let err = waiter_res
            .expect("cancelled waiter timed out while builder flag was active")
            .expect_err("cancelled waiter must not block until builder finishes");
        assert!(!err.is_empty());
        assert!(
            still_building,
            "builder flag must still be active when waiter exits"
        );
    }

    #[test]
    fn lazy_sqlite_story_store_caches_repeated_index_lookups() {
        let _test_guard = STORY_INDEX_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir =
            std::env::temp_dir().join(format!("prts-lazy-sqlite-idx-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("game.sqlite");
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch(include_str!("../../../contracts/sqlite-schema-v1.sql"))
                .unwrap();
            for (k, v) in [
                ("contract", crate::storage::sqlite::CONTRACT),
                ("index_version", "1"),
                ("language", "zh_CN"),
                ("sources_complete", "1"),
                ("derived_complete", "1"),
                ("story_available", "1"),
                ("source_version", "lazy-test"),
            ] {
                conn.execute("INSERT INTO meta VALUES(?1,?2)", [k, v])
                    .unwrap();
            }
            let mut encoder =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            std::io::Write::write_all(&mut encoder, b"{}").unwrap();
            let compressed = encoder.finish().unwrap();
            conn.execute(
                "INSERT INTO source_blobs VALUES('m',2,?1)",
                [compressed.as_slice()],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO sources VALUES('story','zh_CN/gamedata/excel/story_review_table.json','m')",
                [],
            )
            .unwrap();
        }
        let store = ZipStore::new(&db_path);
        assert!(
            !store.is_superseded(),
            "unchanged lazily opened SQLite store must not look superseded"
        );
        let before = index_build_count();
        let first = story_search_index(&db_path, &store).unwrap();
        let second = story_search_index(&db_path, &store).unwrap();
        assert!(
            Arc::ptr_eq(&first, &second),
            "repeated index lookups on unchanged lazy SQLite store must hit cache"
        );
        assert_eq!(index_build_count(), before + 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn independent_data_states_do_not_classify_earlier_generation_as_superseded() {
        let _test_guard = STORY_INDEX_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir =
            std::env::temp_dir().join(format!("prts-independent-lineage-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let zip_a = dir.join("a.zip");
        let zip_b = dir.join("b.zip");
        for path in [&zip_a, &zip_b] {
            crate::storage::write_zip_entries(
                path,
                &[("zh_CN/gamedata/excel/story_review_table.json", b"{}")],
            )
            .unwrap();
        }
        let store_a = ZipStore::new(&zip_a);
        let store_b = ZipStore::new(&zip_b);
        let datasets_a = Datasets::with_lineage(101, 1);
        let datasets_b = Datasets::with_lineage(202, 2);

        let _ = story_search_index_with_datasets(&zip_b, &store_b, Some(&datasets_b)).unwrap();
        let before = index_build_count();
        let a_first =
            story_search_index_with_datasets(&zip_a, &store_a, Some(&datasets_a)).unwrap();
        let a_second =
            story_search_index_with_datasets(&zip_a, &store_a, Some(&datasets_a)).unwrap();
        assert!(
            Arc::ptr_eq(&a_first, &a_second),
            "independent DataState with lower generation must still cache its story index"
        );
        assert_eq!(index_build_count(), before + 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn same_archive_cache_hit_advances_lineage_generation_watermark() {
        let _test_guard = STORY_INDEX_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("prts-aba-watermark-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let zip_a = dir.join("a.zip");
        let zip_b = dir.join("b.zip");
        for path in [&zip_a, &zip_b] {
            crate::storage::write_zip_entries(
                path,
                &[("zh_CN/gamedata/excel/story_review_table.json", b"{}")],
            )
            .unwrap();
        }
        let store_a = ZipStore::new(&zip_a);
        let store_b = ZipStore::new(&zip_b);
        let gen1 = Datasets::with_lineage(777, 1);
        let gen2 = Datasets::with_lineage(777, 2);
        let gen3 = Datasets::with_lineage(777, 3);

        // Gen 1 indexes A; gen 3 switches back to A and hits cache, advancing
        // the lineage watermark to 3.
        let a_gen1 = story_search_index_with_datasets(&zip_a, &store_a, Some(&gen1)).unwrap();
        let a_gen3 = story_search_index_with_datasets(&zip_a, &store_a, Some(&gen3)).unwrap();
        assert!(Arc::ptr_eq(&a_gen1, &a_gen3));
        // An older gen 1 cache hit must not lower the watermark below 3.
        let _ = story_search_index_with_datasets(&zip_a, &store_a, Some(&gen1)).unwrap();

        // A delayed gen 2 reader for archive B must now be classified as
        // superseded and must NOT evict gen 3's active index for A.
        let _ = story_search_index_with_datasets(&zip_b, &store_b, Some(&gen2)).unwrap();
        let before = index_build_count();
        let a_after = story_search_index_with_datasets(&zip_a, &store_a, Some(&gen3)).unwrap();
        assert!(
            Arc::ptr_eq(&a_gen3, &a_after),
            "delayed generation-2 reader must not evict generation-3's active index"
        );
        assert_eq!(index_build_count(), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_deflate_story_supplement_falls_back_to_review_table() {
        let _test_guard = STORY_INDEX_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("prts-corrupt-supp-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let zip_path = dir.join("story.zip");

        let mut buf = Vec::new();
        {
            use std::io::Write as _;
            let mut cursor = std::io::Cursor::new(&mut buf);
            let mut writer = zip::ZipWriter::new(&mut cursor);
            let stored = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            writer
                .start_file("zh_CN/gamedata/excel/story_review_table.json", stored)
                .unwrap();
            writer
                .write_all(br#"{"ev1":{"entryType":"ACTIVITY","infoUnlockDatas":[]}}"#)
                .unwrap();
            let deflated = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            writer
                .start_file("zh_CN/story_supplement.json", deflated)
                .unwrap();
            writer
                .write_all(b"{\"events\":[{\"event_id\":\"sup1\",\"chapters\":[]}]}")
                .unwrap();
            writer.finish().unwrap();
        }
        // Corrupt the compressed payload of `zh_CN/story_supplement.json`
        // (located immediately after its local file header) so flate2 fails
        // with InvalidInput / InvalidData during decompression.
        let needle = b"zh_CN/story_supplement.json";
        let pos = buf
            .windows(needle.len())
            .position(|w| w == needle)
            .expect("local header filename");
        let payload_start = pos + needle.len();
        for b in &mut buf[payload_start..payload_start + 8] {
            *b ^= 0xff;
        }
        std::fs::write(&zip_path, &buf).unwrap();

        let store = ZipStore::new(&zip_path);
        let idx = story_search_index(&zip_path, &store)
            .expect("corrupt optional story_supplement.json must fall back to review table");
        assert!(idx.chapters.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn interrupted_newer_generation_rebuild_blocks_obsolete_generation_publication() {
        let _test_guard = STORY_INDEX_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!(
            "prts-interrupted-watermark-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let zip_a = dir.join("a.zip");
        let zip_b = dir.join("b.zip");
        crate::storage::write_zip_entries(
            &zip_a,
            &[("zh_CN/gamedata/excel/story_review_table.json", b"{}")],
        )
        .unwrap();
        // Make archive B's review table unreadable so gen 2's admitted rebuild
        // fails after reserving the lineage watermark.
        crate::storage::write_zip_entries(
            &zip_b,
            &[("zh_CN/gamedata/excel/story_review_table.json", b"{bad-json")],
        )
        .unwrap();

        let store_a = ZipStore::new(&zip_a);
        let store_b = ZipStore::new(&zip_b);
        let gen1 = Datasets::with_lineage(888, 1);
        let gen2 = Datasets::with_lineage(888, 2);

        // Gen 1 initially populates archive A.
        let _ = story_search_index_with_datasets(&zip_a, &store_a, Some(&gen1)).unwrap();
        // Gen 2 admits a rebuild for archive B, evicts A, reserves watermark 2,
        // and then fails mid-build.
        assert!(story_search_index_with_datasets(&zip_b, &store_b, Some(&gen2)).is_err());

        // A delayed gen 1 reader for A may still build privately to answer its
        // own request, but must NOT republish A globally over watermark 2.
        let _ = story_search_index_with_datasets(&zip_a, &store_a, Some(&gen1)).unwrap();
        let guard = cache().state.lock().unwrap();
        assert!(
            guard.current.is_none(),
            "delayed generation-1 reader must not publish an obsolete index after generation-2 reserved ownership"
        );
        assert_eq!(guard.lineage_watermarks.get(&888), Some(&2));
        drop(guard);

        // An independent DataState hitting archive A must NOT clear state 888's
        // watermark (so a delayed gen 1 of state 888 still cannot evict A).
        let other = Datasets::with_lineage(999, 1);
        let _ = story_search_index_with_datasets(&zip_a, &store_a, Some(&other)).unwrap();
        assert!(story_search_index_with_datasets(&zip_b, &store_b, Some(&gen1)).is_err());
        let guard = cache().state.lock().unwrap();
        assert!(
            guard.current.is_some(),
            "delayed reader from state 888 must not evict shared index after unrelated state 999 hit"
        );
        assert_eq!(guard.lineage_watermarks.get(&888), Some(&2));
        drop(guard);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn damaged_chapter_zip_header_propagates_and_does_not_retain_partial_checkpoint() {
        let _test_guard = STORY_INDEX_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir =
            std::env::temp_dir().join(format!("prts-damaged-chapter-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let zip_path = dir.join("story.zip");

        let mut buf = Vec::new();
        {
            use std::io::Write as _;
            let mut cursor = std::io::Cursor::new(&mut buf);
            let mut writer = zip::ZipWriter::new(&mut cursor);
            let stored = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            writer
                .start_file("zh_CN/gamedata/excel/story_review_table.json", stored)
                .unwrap();
            writer
                .write_all(
                    br#"{"ev1":{"entryType":"ACTIVITY","infoUnlockDatas":[{"storyTxt":"ev/ok","storyCode":"S-1","storyName":"OK"},{"storyTxt":"ev/bad","storyCode":"S-2","storyName":"Bad"}]}}"#,
                )
                .unwrap();
            writer
                .start_file("zh_CN/gamedata/story/ev/ok.json", stored)
                .unwrap();
            writer
                .write_all(br#"{"storyCode":"S-1","storyName":"OK","storyList":[]}"#)
                .unwrap();
            writer
                .start_file("zh_CN/gamedata/story/ev/bad.json", stored)
                .unwrap();
            writer
                .write_all(br#"{"storyCode":"S-2","storyName":"Bad","storyList":[]}"#)
                .unwrap();
            writer.finish().unwrap();
        }
        // Corrupt the local file header signature ("PK\x03\x04") of `ev/bad.json`
        // so `archive.by_name()` fails with `ZipError::InvalidArchive`.
        let needle = b"zh_CN/gamedata/story/ev/bad.json";
        let name_pos = buf
            .windows(needle.len())
            .position(|w| w == needle)
            .expect("local header filename");
        let lfh_pos = name_pos - 30;
        assert_eq!(&buf[lfh_pos..lfh_pos + 4], b"PK\x03\x04");
        buf[lfh_pos] = b'X';
        std::fs::write(&zip_path, &buf).unwrap();

        let store = ZipStore::new(&zip_path);
        let datasets = Datasets::new();
        assert!(
            story_search_index_with_datasets(&zip_path, &store, Some(&datasets)).is_err(),
            "damaged chapter local header must propagate instead of silently omitting the chapter"
        );
        let slot =
            datasets.get_or_init_state::<PartialStoryIndexSlot>("story_search:partial_index");
        assert!(
            slot.lock().unwrap().is_none(),
            "permanent archive integrity error must not retain a partial story checkpoint"
        );
        assert!(
            super::super::reader::read_activity_from_store(&store, "ev1", true, None, 10).is_err(),
            "read_activity must propagate damaged chapter header errors"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_partial_checkpoint_is_retired_when_replacement_catalog_fails() {
        let _test_guard = STORY_INDEX_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir =
            std::env::temp_dir().join(format!("prts-stale-checkpoint-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let zip_a = dir.join("a.zip");
        let zip_b = dir.join("b.zip");
        crate::storage::write_zip_entries(
            &zip_a,
            &[(
                "zh_CN/gamedata/excel/story_review_table.json",
                br#"{"ev1":{"entryType":"ACTIVITY","infoUnlockDatas":[{"storyTxt":"ev/ok","storyCode":"S-1","storyName":"OK"}]}}"#,
            )],
        )
        .unwrap();
        crate::storage::write_zip_entries(
            &zip_b,
            &[("zh_CN/gamedata/excel/story_review_table.json", b"{bad-json")],
        )
        .unwrap();

        let store_a = ZipStore::new(&zip_a);
        let store_b = ZipStore::new(&zip_b);
        let datasets = Datasets::new();
        let slot =
            datasets.get_or_init_state::<PartialStoryIndexSlot>("story_search:partial_index");
        let identity_a = store_a.opened_identity().unwrap().expect("identity a");
        *slot.lock().unwrap() = Some(PartialStoryIndex {
            identity: identity_a,
            manifest: Vec::new(),
            completed: std::collections::BTreeMap::new(),
        });

        // A retryable cancellation on the same archive preserves the checkpoint.
        let cancelled = Arc::new(AtomicBool::new(true));
        let _scope = cancellation::Scope::enter(cancelled);
        assert!(story_search_index_with_datasets(&zip_a, &store_a, Some(&datasets)).is_err());
        drop(_scope);
        assert!(
            slot.lock().unwrap().is_some(),
            "same-identity retryable failure should preserve partial checkpoint"
        );

        // Replacing the story archive with a broken review table must retire
        // the obsolete archive's checkpoint immediately before catalog load.
        assert!(story_search_index_with_datasets(&zip_b, &store_b, Some(&datasets)).is_err());
        assert!(
            slot.lock().unwrap().is_none(),
            "stale partial checkpoint must be cleared when a different archive fails catalog load"
        );

        // If another DataState publishes archive A into the shared index while
        // `datasets` still holds a partial checkpoint for A, a subsequent cache
        // hit from `datasets` must release that redundant checkpoint.
        let other = Datasets::new();
        let _ = story_search_index_with_datasets(&zip_a, &store_a, Some(&other)).unwrap();
        let identity_a = store_a.opened_identity().unwrap().expect("identity a");
        *slot.lock().unwrap() = Some(PartialStoryIndex {
            identity: identity_a,
            manifest: Vec::new(),
            completed: std::collections::BTreeMap::new(),
        });
        let _ = story_search_index_with_datasets(&zip_a, &store_a, Some(&datasets)).unwrap();
        assert!(
            slot.lock().unwrap().is_none(),
            "shared cache hit must release redundant same-archive partial checkpoint"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
