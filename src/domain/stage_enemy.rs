//! Stage/enemy cross-source fusion — port of TS `data/stageEnemy.ts`.

use std::path::Path;
use std::sync::Arc;

use serde_json::{json, Value};

use crate::domain::enemy::{db_levels, handbook, name_to_enemy_id};
use crate::domain::enemy_db::parse_level;
use crate::domain::enemy_stage_stats::format_cached_stage_stats;
use crate::domain::enemy_stats::overwritten_enemy_name;
use crate::domain::level_parser::{enemy_refs, level_path, spawn_counts};
use crate::domain::messages;
use crate::domain::stage::stages_map;
use crate::domain::view::DataView;
use crate::storage::projection::Projection;
use crate::storage::{DirectoryStore, JsonStore};

/// TS `levelsStore()`: rooted at `<effectiveLevelsPath>/zh_CN/gamedata/levels`
/// (the view's levels_root IS effectiveLevelsPath — the data root, not the
/// levels subdir).
fn levels_store(view: &DataView) -> Option<DirectoryStore> {
    view.levels_store()
}

/// TS prints the STATIC sync target in the missing message, not the
/// effective generation dir — the tool layer passes it in.
fn load_level_json(view: &DataView, stage: &Value) -> Result<Value, String> {
    let Some(level_id) = stage.get("levelId").and_then(Value::as_str) else {
        return Err("该关卡没有 levelId，可能是非战斗/特殊关卡。".to_string());
    };
    let path = level_path(level_id);
    let Some(store) = levels_store(view) else {
        return Err(format!("未找到关卡战斗文件：{path}。"));
    };
    if !store.exists(&path).unwrap_or(false) {
        return Err(format!("未找到关卡战斗文件：{path}。"));
    }
    // These consumers need spawn actions and enemy overrides, not map tiles
    // or routes. Projection still validates the entire JSON document.
    let raw = store
        .read_json_projected(
            &path,
            Projection::Fields(&[("waves", Projection::All), ("enemyDbRefs", Projection::All)]),
        )
        .map_err(|e| e.to_string())?;
    if !raw.is_object() {
        return Err(format!("关卡战斗文件格式异常：{path}。"));
    }
    Ok(raw)
}

fn handbook_name(view: &DataView, enemy_id: &str) -> String {
    handbook(view)
        .ok()
        .and_then(|h| {
            h.pointer("/enemyData")
                .and_then(Value::as_object)
                .and_then(|d| d.get(enemy_id))
                .and_then(|e| e.get("name").and_then(Value::as_str).map(str::to_string))
        })
        .unwrap_or_else(|| enemy_id.to_string())
}

fn stage_label(stage: &Value, stage_id: &str) -> String {
    let name = stage
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("（无名）");
    let code = stage
        .get("code")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(stage_id);
    format!("{name} {code}（{stage_id}）")
}

/// count desc, then ICU localeCompare on the enemy id (the documented
/// sort-collision divergence from codepoint order).
fn sorted_counts(counts: &crate::domain::enemy_db::OrderedMap<i64>) -> Vec<(String, i64)> {
    let mut entries: Vec<(String, i64)> = counts
        .iter()
        .map(|(id, count)| (id.to_string(), *count))
        .collect();
    entries.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| crate::text::js_compat::locale_compare(&a.0, &b.0))
    });
    entries
}

struct StageEnemySources {
    stage: Value,
    counts: crate::domain::enemy_db::OrderedMap<i64>,
    /// enemyDbRefs keyed by id: (level, overwrittenData) — owned copies so
    /// the struct has no self-borrow.
    owned_refs: std::collections::BTreeMap<String, (Option<Value>, Option<Value>)>,
}

/// Shared load for getStageEnemies / getEnemyStageInfo; `Err` carries the
/// exact message text.
fn load_stage_sources(view: &DataView, stage_id: &str) -> Result<StageEnemySources, String> {
    let stages = stages_map(view).map_err(|message| format!("读取关卡敌人失败：{message}"))?;
    let Some(stage) = stages.get(stage_id) else {
        return Err(format!(
            "未找到关卡：{}。",
            serde_json::to_string(stage_id).unwrap_or_default()
        ));
    };
    let stage = stage.clone();
    let level = load_level_json(view, &stage)?;
    let counts = spawn_counts(&level);
    let owned_refs: std::collections::BTreeMap<String, (Option<Value>, Option<Value>)> =
        enemy_refs(&level)
            .iter()
            .map(|(id, r)| (id.clone(), (r.level.cloned(), r.overwritten_data.cloned())))
            .collect();
    Ok(StageEnemySources {
        stage,
        counts,
        owned_refs,
    })
}

impl StageEnemySources {
    fn ref_of(&self, enemy_id: &str) -> Option<OwnedEnemyRef<'_>> {
        self.owned_refs
            .get(enemy_id)
            .map(|(level, overwritten)| OwnedEnemyRef {
                level: level.as_ref(),
                overwritten_data: overwritten.as_ref(),
            })
    }
}

struct OwnedEnemyRef<'a> {
    level: Option<&'a Value>,
    overwritten_data: Option<&'a Value>,
}

/// `buildStageEnemies`: Err carries the exact message text.
pub fn build_stage_enemies(
    view: &DataView,
    levels_path: &Path,
    stage_id: &str,
) -> Result<Value, String> {
    if view.levels_root.is_none() {
        return Err(messages::levels_missing_message("关卡战斗", levels_path));
    }
    let sources = load_stage_sources(view, stage_id)?;

    if sources.counts.is_empty() {
        return Ok(json!({
            "stage_id": stage_id,
            "stage_label": stage_label(&sources.stage, stage_id),
            "total": 0,
            "enemies": [],
            "empty_reason": "no_match",
        }));
    }

    let db = db_levels(view)?;
    let enemies: Vec<Value> = sorted_counts(&sources.counts)
        .into_iter()
        .map(|(enemy_id, count)| {
            let r#ref = sources.ref_of(&enemy_id);
            let level_no = parse_level(r#ref.as_ref().and_then(|r| r.level));
            let stats_text = format_cached_stage_stats(
                Some(&db),
                &enemy_id,
                level_no,
                r#ref.as_ref().and_then(|r| r.overwritten_data),
            );
            let name = overwritten_enemy_name(r#ref.as_ref().and_then(|r| r.overwritten_data))
                .unwrap_or_else(|| handbook_name(view, &enemy_id));
            json!({
                "enemy_id": enemy_id,
                "name": name,
                "count": count,
                "level": level_no,
                "overwritten": r#ref.as_ref().and_then(|r| r.overwritten_data).is_some(),
                "stats_text": stats_text,
            })
        })
        .collect();

    Ok(json!({
        "stage_id": stage_id,
        "stage_label": stage_label(&sources.stage, stage_id),
        "total": enemies.len(),
        "enemies": enemies,
    }))
}

pub fn render_stage_enemies(data: &Value) -> String {
    if data["empty_reason"].as_str() == Some("no_match") {
        return format!(
            "关卡 {} 未解析到实际出怪。",
            serde_json::to_string(data["stage_id"].as_str().unwrap_or_default())
                .unwrap_or_default()
        );
    }
    let mut lines = vec![format!(
        "# {} — 敌人列表",
        data["stage_label"].as_str().unwrap_or("")
    )];
    for enemy in data["enemies"].as_array().cloned().unwrap_or_default() {
        lines.push(format!(
            "\n## {}（{}）",
            enemy["name"].as_str().unwrap_or(""),
            enemy["enemy_id"].as_str().unwrap_or("")
        ));
        lines.push(format!(
            "- **出场数量**：{}",
            enemy["count"].as_i64().unwrap_or(0)
        ));
        lines.push(format!(
            "- **敌人等级**：{}",
            enemy["level"].as_i64().unwrap_or(0)
        ));
        if enemy["overwritten"].as_bool().unwrap_or(false) {
            lines.push("- **关卡覆盖**：是".to_string());
        }
        lines.push(format!(
            "- **战斗属性**：{}",
            enemy["stats_text"].as_str().unwrap_or("")
        ));
    }
    lines.join("\n")
}

// ---------------------------------------------------------------------------
// get_enemy_appearances (reverse index)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct PartialAppearanceBuild {
    /// Only stages whose level read completed cleanly are checkpointed so
    /// transient I/O errors are retried on resume without duplicating entries.
    completed: std::collections::BTreeMap<usize, Vec<(String, i64)>>,
}

fn enemy_appearance_index(view: &DataView) -> Result<Arc<AppearanceIndex>, String> {
    // Preserve per-generation scan progress across caller timeouts so slow cold
    // builds finish on retry without publishing partial data; retain checkpoints
    // until Datasets::get_or_load_counted actually publishes the index.
    let progress = view
        .datasets
        .get_or_init_state::<std::sync::Mutex<PartialAppearanceBuild>>(
            "stage_enemy:enemy_appearance_progress",
        );
    let result = view.datasets.get_or_load_counted(
        "stage_enemy:enemy_appearance_index",
        || {
            let stages = stages_map(view)?;
            let Some(store) = levels_store(view) else {
                return Ok(crate::domain::enemy_db::OrderedMap::new());
            };
            let mut state = progress.lock().expect("enemy appearance progress lock");
            let entries: Vec<(&String, &Value)> = stages.iter().collect();
            let mut first_io_error: Option<String> = None;
            for (ordinal, (_stage_id, stage)) in entries.iter().enumerate() {
                if state.completed.contains_key(&ordinal) {
                    continue;
                }
                crate::text::cancellation::check()?;
                let Some(level_id) = stage.get("levelId").and_then(Value::as_str) else {
                    state.completed.insert(ordinal, Vec::new());
                    continue;
                };
                let path = level_path(level_id);
                // Checkpoint confirmed-absent or permanently corrupt/unsafe
                // levels so partial datasets on slow storage make forward
                // progress across retries, while leaving transient storage I/O
                // errors uncheckpointed for retry.
                match store.exists(&path) {
                    Ok(false) => {
                        state.completed.insert(ordinal, Vec::new());
                        continue;
                    }
                    Err(err) if err.is_permanent_entry_error() => {
                        state.completed.insert(ordinal, Vec::new());
                        continue;
                    }
                    Err(err) => {
                        first_io_error.get_or_insert_with(|| err.to_string());
                        continue;
                    }
                    Ok(true) => {}
                }
                crate::text::cancellation::check()?;
                // Reverse lookup only counts wave actions. Map tiles, routes,
                // and enemy attribute overrides are used by other tools, not
                // by this index, and need not become temporary Value trees.
                let level = match store
                    .read_json_projected(&path, Projection::Fields(&[("waves", Projection::All)]))
                {
                    Ok(level) => level,
                    Err(err) if err.is_permanent_entry_error() => {
                        state.completed.insert(ordinal, Vec::new());
                        continue;
                    }
                    Err(err) => {
                        first_io_error.get_or_insert_with(|| err.to_string());
                        continue;
                    }
                };
                if !level.is_object() {
                    state.completed.insert(ordinal, Vec::new());
                    continue;
                }
                let counts: Vec<(String, i64)> = spawn_counts(&level)
                    .iter()
                    .map(|(enemy_id, count)| (enemy_id.to_owned(), *count))
                    .collect();
                state.completed.insert(ordinal, counts);
            }
            // Recheck cancellation and ensure no stage hit a transient I/O
            // failure before aggregating; keep `state.completed` intact until
            // the cache accepts the completed index so a late deadline never
            // discards resumable scan progress.
            crate::text::cancellation::check()?;
            if let Some(error) = first_io_error {
                return Err(error);
            }
            let mut index = AppearanceIndex::new();
            for (ordinal, (stage_id, _)) in entries.iter().enumerate() {
                if ordinal % 64 == 0 {
                    crate::text::cancellation::check()?;
                }
                if let Some(counts) = state.completed.get(&ordinal) {
                    for (enemy_id, count) in counts {
                        if let Some(entry) = index.get_mut(enemy_id) {
                            entry.push(((*stage_id).clone(), *count));
                        } else {
                            index.insert(enemy_id, vec![((*stage_id).clone(), *count)]);
                        }
                    }
                }
            }
            crate::text::cancellation::check()?;
            Ok(index)
        },
        |index| index.len() as u64,
    );
    // Clear the per-stage checkpoint whenever the index was published into this
    // generation's cache, even if the initiating caller's deadline expired right
    // after publication.
    if view
        .datasets
        .is_loaded("stage_enemy:enemy_appearance_index")
    {
        if let Ok(mut state) = progress.lock() {
            state.completed.clear();
        }
    }
    result
}

/// enemyId → [(stageId, spawn count)] in stage-table + level-file order.
type AppearanceIndex = crate::domain::enemy_db::OrderedMap<Vec<(String, i64)>>;

/// resolveEnemyId: name map first, then a raw enemyData key pass-through.
fn resolve_enemy_id(view: &DataView, name: &str) -> Result<Option<String>, String> {
    if let Some(id) = name_to_enemy_id(view)?
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, id)| id.clone())
    {
        return Ok(Some(id));
    }
    let handbook = handbook(view)?;
    Ok(handbook
        .pointer("/enemyData")
        .and_then(Value::as_object)
        .is_some_and(|d| d.contains_key(name))
        .then(|| name.to_string()))
}

/// `buildEnemyAppearances`: Err carries the exact message text.
/// Single source of truth for whether `get_enemy_appearances` can serve from
/// the precomputed SQLite index instead of scanning level files. Propagates
/// SQLite metadata read failures instead of silently misclassifying them.
pub(crate) fn enemy_appearances_use_sqlite_index(view: &DataView) -> Result<bool, String> {
    if view.levels_root.is_none() {
        return Ok(false);
    }
    let Some(db) = view.database() else {
        return Ok(false);
    };
    Ok(db.metadata("appearances_unavailable")?.as_deref() != Some("1"))
}

/// Resolve both whether SQLite serves `get_enemy_appearances` and whether the
/// call can use the fast point-query lane, once per request.
pub(crate) fn classify_enemy_appearances_route(view: &DataView) -> Result<(bool, bool), String> {
    let use_sqlite_index = enemy_appearances_use_sqlite_index(view)?;
    let fast_slot = use_sqlite_index
        || view.levels_root.is_none()
        || view
            .datasets
            .is_loaded("stage_enemy:enemy_appearance_index");
    Ok((use_sqlite_index, fast_slot))
}

pub fn build_enemy_appearances(
    view: &DataView,
    levels_path: &Path,
    name: &str,
    limit: i64,
    offset: i64,
) -> Result<Value, String> {
    let use_sqlite_index = enemy_appearances_use_sqlite_index(view)
        .map_err(|message| format!("读取敌人出场关卡失败：{message}"))?;
    build_enemy_appearances_routed(view, levels_path, name, limit, offset, use_sqlite_index)
}

pub(crate) fn build_enemy_appearances_routed(
    view: &DataView,
    levels_path: &Path,
    name: &str,
    limit: i64,
    offset: i64,
    use_sqlite_index: bool,
) -> Result<Value, String> {
    if let Some(err) = messages::validate_bounds("limit", limit, Some(1), Some(200))
        .or_else(|| messages::validate_bounds("offset", offset, Some(0), None))
    {
        return Err(err);
    }
    if view.levels_root.is_none() {
        return Err(messages::levels_missing_message("关卡战斗", levels_path));
    }
    let enemy_id = match resolve_enemy_id(view, name) {
        Ok(Some(id)) => id,
        Ok(None) => {
            return Err(format!(
                "未找到敌人：{}。",
                serde_json::to_string(name).unwrap_or_default()
            ))
        }
        Err(message) => return Err(format!("读取敌人出场关卡失败：{message}")),
    };
    let appearances = if use_sqlite_index {
        view.database()
            .expect("indexed appearances require database")
            .enemy_appearances(&enemy_id)
            .map_err(|message| format!("读取敌人出场关卡失败：{message}"))?
    } else {
        match enemy_appearance_index(view) {
            Ok(index) => index.get(&enemy_id).cloned().unwrap_or_default(),
            Err(message) => return Err(format!("读取敌人出场关卡失败：{message}")),
        }
    };
    let stages = match stages_map(view) {
        Ok(s) => s,
        Err(message) => return Err(format!("读取敌人出场关卡失败：{message}")),
    };

    let total = appearances.len();
    let start = (offset.max(0) as usize).min(total);
    let end = (offset.saturating_add(limit).max(0) as usize).min(total);
    let page = appearances.get(start..end).unwrap_or(&[]);
    let enemy_name = handbook_name(view, &enemy_id);
    if page.is_empty() {
        return Ok(json!({
            "enemy_id": enemy_id,
            "enemy_name": enemy_name,
            "total": total,
            "offset": offset,
            "limit": limit,
            "stages": [],
            "empty_reason": if total == 0 { "no_match" } else { "offset_out_of_range" },
        }));
    }

    let stage_entries: Vec<Value> = page
        .iter()
        .map(|(stage_id, count)| {
            let stage = stages.get(stage_id).cloned().unwrap_or_else(|| json!({}));
            json!({
                "stage_id": stage_id,
                "stage_name": stage.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("（无名）"),
                "code": stage.get("code").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(stage_id),
                "count": count,
            })
        })
        .collect();

    Ok(json!({
        "enemy_id": enemy_id,
        "enemy_name": enemy_name,
        "total": total,
        "offset": offset,
        "limit": limit,
        "stages": stage_entries,
    }))
}

pub fn render_enemy_appearances(data: &Value) -> String {
    if data["empty_reason"].as_str() == Some("no_match") {
        return format!(
            "未找到 {}（{}）的实际出场关卡。",
            data["enemy_name"].as_str().unwrap_or(""),
            data["enemy_id"].as_str().unwrap_or("")
        );
    }
    if data["empty_reason"].as_str() == Some("offset_out_of_range") {
        return format!(
            "offset {} 超出范围（共 {} 条）。",
            data["offset"].as_i64().unwrap_or(0),
            data["total"].as_i64().unwrap_or(0)
        );
    }
    let mut lines = vec![format!(
        "# {}（{}）— 出场关卡（共 {} 个）",
        data["enemy_name"].as_str().unwrap_or(""),
        data["enemy_id"].as_str().unwrap_or(""),
        data["total"].as_i64().unwrap_or(0)
    )];
    for stage in data["stages"].as_array().cloned().unwrap_or_default() {
        lines.push(format!(
            "- **{}** {}（{}）：{} 个",
            stage["stage_name"].as_str().unwrap_or(""),
            stage["code"].as_str().unwrap_or(""),
            stage["stage_id"].as_str().unwrap_or(""),
            stage["count"].as_i64().unwrap_or(0)
        ));
    }
    let offset = data["offset"].as_i64().unwrap_or(0);
    let limit = data["limit"].as_i64().unwrap_or(0);
    let total = data["total"].as_i64().unwrap_or(0);
    let next_offset = offset.saturating_add(limit);
    lines.push(format!(
        "\n（显示第 {}–{} 条，共 {total} 条。使用 offset={next_offset} 查看下一页）",
        offset.saturating_add(1),
        next_offset.min(total)
    ));
    lines.join("\n")
}

// ---------------------------------------------------------------------------
// getEnemyStageInfo (enemy + stage_id path — pure text result)
// ---------------------------------------------------------------------------

pub fn get_enemy_stage_info(
    view: &DataView,
    levels_path: &Path,
    name: &str,
    stage_id: &str,
) -> String {
    if view.levels_root.is_none() {
        return messages::levels_missing_message("关卡战斗", levels_path);
    }
    let enemy_id = match resolve_enemy_id(view, name) {
        Ok(Some(id)) => id,
        Ok(None) => {
            return format!(
                "未找到敌人：{}。",
                serde_json::to_string(name).unwrap_or_default()
            )
        }
        Err(message) => return format!("读取关卡敌人失败：{message}"),
    };
    let sources = match load_stage_sources(view, stage_id) {
        Ok(s) => s,
        Err(message) => return message,
    };

    let Some(count) = sources.counts.get(&enemy_id).copied() else {
        return format!(
            "{}（{enemy_id}）未在关卡 {} 实际出场。",
            handbook_name(view, &enemy_id),
            serde_json::to_string(stage_id).unwrap_or_default()
        );
    };
    let Some(r#ref) = sources.ref_of(&enemy_id) else {
        return format!(
            "关卡 {} 缺少 {enemy_id} 的 enemyDbRefs。",
            serde_json::to_string(stage_id).unwrap_or_default()
        );
    };

    let level_no = parse_level(r#ref.level);
    let db = match db_levels(view) {
        Ok(db) => db,
        Err(message) => return format!("读取关卡敌人失败：{message}"),
    };
    let stats_text =
        format_cached_stage_stats(Some(&db), &enemy_id, level_no, r#ref.overwritten_data);
    let enemy_name = overwritten_enemy_name(r#ref.overwritten_data)
        .unwrap_or_else(|| handbook_name(view, &enemy_id));
    let mut lines = vec![format!(
        "# {enemy_name}（{enemy_id}）@ {}",
        stage_label(&sources.stage, stage_id)
    )];
    lines.push(format!("- **出场数量**：{count}"));
    lines.push(format!("- **敌人等级**：{level_no}"));
    if r#ref.overwritten_data.is_some() {
        lines.push("- **关卡覆盖**：是".to_string());
    }
    lines.push(format!("- **战斗属性**：{stats_text}"));
    lines.join("\n")
}

pub fn sqlite_export(view: &DataView) -> Result<Vec<(String, String, i64)>, String> {
    Ok(enemy_appearance_index(view)?
        .iter()
        .flat_map(|(enemy, rows)| {
            rows.iter()
                .map(move |(stage, count)| (enemy.to_owned(), stage.clone(), *count))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::datasets::Datasets;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn cancelled_enemy_appearance_scan_does_not_publish_partial_index() {
        let root = std::env::temp_dir().join(format!("prts-enemy-cancel-{}", uuid::Uuid::new_v4()));
        let excel = root.join("excel");
        let levels = root.join("levels");
        std::fs::create_dir_all(&excel).unwrap();
        std::fs::create_dir_all(&levels).unwrap();
        std::fs::write(
            excel.join("stage_table.json"),
            r#"{"stages":{"s1":{"stageId":"s1","code":"1-1","name":"A","levelId":"obt/main/level_1"},"s2":{"stageId":"s2","code":"1-2","name":"B","levelId":"obt/main/level_2"}}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(levels.join("zh_CN/gamedata/levels/obt/main")).unwrap();
        let level1 = levels.join("zh_CN/gamedata/levels/obt/main/level_1.json");
        let level2 = levels.join("zh_CN/gamedata/levels/obt/main/level_2.json");
        std::fs::write(
            &level1,
            r#"{"waves":[{"fragments":[{"actions":[{"actionType":"SPAWN","key":"enemy_1","count":2}]}]}]}"#,
        )
        .unwrap();
        std::fs::write(
            &level2,
            r#"{"waves":[{"fragments":[{"actions":[{"actionType":"SPAWN","key":"enemy_1","count":3}]}]}]}"#,
        )
        .unwrap();
        let view = DataView {
            excel_root: Some(excel),
            levels_root: Some(levels),
            story_zip: None,
            excel_zip: None,
            levels_zip: None,
            database: None,
            datasets: Arc::new(Datasets::default()),
        };
        // Seed progress as if stage s1 completed right before a timeout, then
        // interrupt before s2: nothing is published yet, and deleting level_1
        // proves retry resumes from s2 without rereading or duplicating s1.
        {
            let progress = view
                .datasets
                .get_or_init_state::<std::sync::Mutex<PartialAppearanceBuild>>(
                    "stage_enemy:enemy_appearance_progress",
                );
            let mut state = progress.lock().unwrap();
            state.completed.insert(0, vec![("enemy_1".to_string(), 2)]);
        }
        {
            let token = Arc::new(AtomicBool::new(true));
            let _scope = crate::text::cancellation::Scope::enter(token);
            assert!(enemy_appearance_index(&view).is_err());
        }
        std::fs::remove_file(&level1).unwrap();
        let built = enemy_appearance_index(&view).expect("resumed retry succeeds");
        assert_eq!(
            built.get("enemy_1").map(Vec::as_slice),
            Some(&[("s1".to_string(), 2), ("s2".to_string(), 3)][..])
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn overlong_level_filename_is_skipped_without_failing_valid_stages() {
        let root =
            std::env::temp_dir().join(format!("prts-enemy-namelen-{}", uuid::Uuid::new_v4()));
        let excel = root.join("excel");
        let levels = root.join("levels");
        std::fs::create_dir_all(&excel).unwrap();
        std::fs::create_dir_all(levels.join("zh_CN/gamedata/levels/obt/main")).unwrap();
        let overlong = format!("obt/main/{}", "x".repeat(300));
        std::fs::write(
            excel.join("stage_table.json"),
            format!(
                r#"{{"stages":{{"s_bad":{{"stageId":"s_bad","code":"0-0","name":"Bad","levelId":"{overlong}"}},"s_ok":{{"stageId":"s_ok","code":"1-1","name":"OK","levelId":"obt/main/level_ok"}}}}}}"#
            ),
        )
        .unwrap();
        std::fs::write(
            levels.join("zh_CN/gamedata/levels/obt/main/level_ok.json"),
            r#"{"waves":[{"fragments":[{"actions":[{"actionType":"SPAWN","key":"enemy_ok","count":4}]}]}]}"#,
        )
        .unwrap();
        let view = DataView {
            excel_root: Some(excel),
            levels_root: Some(levels),
            story_zip: None,
            excel_zip: None,
            levels_zip: None,
            database: None,
            datasets: Arc::new(Datasets::default()),
        };
        let built = enemy_appearance_index(&view)
            .expect("overlong level filename must be skipped instead of failing the index");
        assert_eq!(
            built.get("enemy_ok").map(Vec::as_slice),
            Some(&[("s_ok".to_string(), 4)][..])
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn cyclic_level_symlink_is_skipped_without_failing_valid_stages() {
        let root = std::env::temp_dir().join(format!("prts-enemy-eloop-{}", uuid::Uuid::new_v4()));
        let excel = root.join("excel");
        let levels = root.join("levels");
        let main_dir = levels.join("zh_CN/gamedata/levels/obt/main");
        std::fs::create_dir_all(&excel).unwrap();
        std::fs::create_dir_all(&main_dir).unwrap();
        std::os::unix::fs::symlink(
            main_dir.join("level_loop.json"),
            main_dir.join("level_loop.json"),
        )
        .unwrap();
        std::fs::write(
            excel.join("stage_table.json"),
            r#"{"stages":{"s_loop":{"stageId":"s_loop","code":"0-0","name":"Loop","levelId":"obt/main/level_loop"},"s_ok":{"stageId":"s_ok","code":"1-1","name":"OK","levelId":"obt/main/level_ok"}}}"#,
        )
        .unwrap();
        std::fs::write(
            main_dir.join("level_ok.json"),
            r#"{"waves":[{"fragments":[{"actions":[{"actionType":"SPAWN","key":"enemy_ok","count":5}]}]}]}"#,
        )
        .unwrap();
        let view = DataView {
            excel_root: Some(excel),
            levels_root: Some(levels),
            story_zip: None,
            excel_zip: None,
            levels_zip: None,
            database: None,
            datasets: Arc::new(Datasets::default()),
        };
        let built = enemy_appearance_index(&view)
            .expect("cyclic symlink level must be skipped instead of failing the index");
        assert_eq!(
            built.get("enemy_ok").map(Vec::as_slice),
            Some(&[("s_ok".to_string(), 5)][..])
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
