//! Story full-text search — port of TS `data/storySearch.ts`.
//!
//! The shared index is keyed by the opened archive identity. A single
//! builder runs outside the cache mutex and publishes only if still current.
//! Interrupted builds keep their checkpoints in the owning data view.

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};

use super::packed_lines::PackedLines;
use super::reader::{
    format_line_parts, is_memoir_event, load_event_table_for_index, py_repr, read_story_for_index,
};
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
    builds: u64,
    building: bool,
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
            }
            self.cache.ready.notify_all();
        }
    }
}

static INDEX_CACHE: OnceLock<SharedIndexCache> = OnceLock::new();

fn cache() -> &'static SharedIndexCache {
    INDEX_CACHE.get_or_init(SharedIndexCache::default)
}

/// Diagnostic descriptor for the file currently at this path. Cache keys
/// use the opened handle, which may still refer to an earlier generation.
pub fn zip_descriptor(zip_path: &Path) -> Option<String> {
    crate::storage::identity::path_token(zip_path)
}

/// Total index builds since process start (diagnostics/bench evidence).
pub fn index_build_count() -> u64 {
    cache().state.lock().expect("story index lock").builds
}

/// The shared index: cached by opened archive identity, rebuilt once per archive generation.
pub fn story_search_index(
    _zip_path: &Path,
    store: &ZipStore,
) -> Result<Arc<StorySearchIndex>, String> {
    const SLOT: &str = "story_search:story_search_index";
    let cache = cache();
    cancellation::check()?;
    let Some(identity_key) = store.opened_identity()? else {
        return Ok(Arc::new(build_story_search_index(store)?));
    };
    {
        let mut guard = cache.state.lock().expect("story index lock");
        loop {
            cancellation::check()?;
            if let Some((descriptor, index)) = guard.current.as_ref() {
                if descriptor == &identity_key {
                    let index = Arc::clone(index);
                    crate::diagnostics::record_hit(SLOT);
                    crate::diagnostics::record_loaded(SLOT, index.chapters.len() as u64);
                    return Ok(index);
                }
            }
            if !guard.building {
                guard.building = true;
                break;
            }
            let (next, _) = cache
                .ready
                .wait_timeout(guard, STORY_INDEX_WAIT_POLL)
                .expect("story index lock");
            guard = next;
        }
    }
    let mut build_guard = StoryBuildGuard { cache, done: false };
    if store.is_superseded() {
        drop(build_guard);
        return Ok(Arc::new(build_story_search_index(store)?));
    }
    crate::diagnostics::record_miss(SLOT);
    let index = Arc::new(build_story_search_index(store)?);
    let superseded_after = store.is_superseded();
    {
        let mut guard = cache.state.lock().expect("story index lock");
        guard.builds += 1;
        if !superseded_after {
            crate::diagnostics::record_loaded(SLOT, index.chapters.len() as u64);
            guard.current = Some((identity_key, Arc::clone(&index)));
        }
        guard.building = false;
        build_guard.done = true;
    }
    cache.ready.notify_all();
    Ok(index)
}

fn build_story_search_index(store: &ZipStore) -> Result<StorySearchIndex, String> {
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
    let chapters = load_index_chapters(store, &jobs)?;
    Ok(StorySearchIndex {
        event_ids,
        chapters,
    })
}

type ChapterJob<'a> = (&'a str, &'a str, &'a Value);

/// At most four readers share serialized ZIP access, then parse independently.
/// Ordinals restore the exact oracle order, including which failure surfaces.
fn load_index_chapters(
    store: &ZipStore,
    jobs: &[ChapterJob<'_>],
) -> Result<Vec<StorySearchChapter>, String> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(4)
        .min(jobs.len());
    let next = AtomicUsize::new(0);
    let token = cancellation::current();
    let mut results = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let _scope = token.clone().map(cancellation::Scope::enter);
                    let mut completed = Vec::new();
                    while cancellation::check().is_ok() {
                        let ordinal = next.fetch_add(1, Ordering::Relaxed);
                        let Some(&(event_id, story_key, data)) = jobs.get(ordinal) else {
                            break;
                        };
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
    cancellation::check()?;
    results.sort_unstable_by_key(|(ordinal, _)| *ordinal);
    let mut chapters = Vec::with_capacity(results.len());
    for (_, result) in results {
        if let Some(chapter) = result? {
            chapters.push(chapter);
        }
    }
    Ok(chapters)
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
        StorySearchQuery {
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
        StorySearchQuery {
            pattern,
            character,
            line_type,
            context_lines,
            max_results,
            event_id,
        },
    )
}

pub(super) struct StorySearchQuery<'a> {
    pub(super) pattern: &'a str,
    pub(super) character: Option<&'a str>,
    pub(super) line_type: Option<&'a str>,
    pub(super) context_lines: i64,
    pub(super) max_results: i64,
    pub(super) event_id: Option<&'a str>,
}

fn build_story_search_inner(store: &ZipStore, args: StorySearchQuery<'_>) -> Result<Value, String> {
    let StorySearchQuery {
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
            return super::sqlite_search::search(&db, &args, &regex);
        }
    }
    let index =
        story_search_index(zip_path, store).map_err(|e| format!("读取剧情数据索引失败：{e}"))?;

    if let Some(event_id) = event_id {
        if !index.event_ids.contains(event_id) {
            return Err(format!("未找到匹配的活动：{}。", py_repr(Some(event_id))));
        }
    }

    let mut results: Vec<Value> = Vec::new();
    let character_lower = character.map(str::to_lowercase);
    'chapters: for chapter in &index.chapters {
        cancellation::check()?;
        if event_id.is_some_and(|event| chapter.event_id != event) {
            continue;
        }
        for (line_index, line) in chapter.lines.iter().enumerate() {
            if line_index % 64 == 0 {
                cancellation::check()?;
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
                    let line = chapter.lines.get(j).expect("bounded context");
                    json!({
                        "text": format_line_parts(line.line_type, line.role, line.text),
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
            if results.len() as i64 >= max_results {
                break 'chapters;
            }
        }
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
    let results = data["results"].as_array().map(Vec::as_slice).unwrap_or(&[]);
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
    for r in results {
        let context = r["context"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[])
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
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;

    static STORY_INDEX_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn cancelled_story_index_waiter_exits_while_builder_runs() {
        let _test_guard = STORY_INDEX_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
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
            let res = story_search_index(&w_path, &w_store).map(|_| ());
            let _ = waiter_tx.send(res);
        });
        std::thread::sleep(Duration::from_millis(15));
        token.store(true, Ordering::Release);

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
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
