//! Unified full-text search across operator data — port of TS
//! `data/search.ts`.

use std::path::Path;
use std::sync::Arc;

use serde_json::{json, Value};

use crate::domain::messages;
use crate::domain::operator::{character_table, charword_table, handbook_table, name_to_char_id};
use crate::domain::view::DataView;
use crate::text::sanitizer::strip_wikitext;

struct OperatorSearchRecord {
    operator: String,
    category: String,
    field: String,
    text: String,
}

fn operator_search_records(view: &DataView) -> Result<Arc<Vec<OperatorSearchRecord>>, String> {
    view.datasets.get_or_load_counted(
        "search:search_records",
        || {
            let ct = character_table(view)?;
            let handbook = handbook_table(view)?;
            let charwords = charword_table(view)?;

            // charId → voice entries with text (insertion order).
            let mut charid_to_voices: std::collections::HashMap<String, Vec<&Value>> =
                std::collections::HashMap::new();
            if let Some(words) = charwords.pointer("/charWords").and_then(Value::as_object) {
                for entry in words.values() {
                    let Some(char_id) = entry.get("charId").and_then(Value::as_str) else {
                        continue;
                    };
                    if entry.get("voiceText").and_then(Value::as_str).is_none() {
                        continue;
                    }
                    charid_to_voices
                        .entry(char_id.to_string())
                        .or_default()
                        .push(entry);
                }
            }

            let mut records = Vec::new();
            for (name, char_id) in name_to_char_id(view)?.iter() {
                let Some(info) = ct.as_object().and_then(|m| m.get(char_id)) else {
                    continue;
                };
                records.push(OperatorSearchRecord {
                    operator: name.clone(),
                    category: "basic".to_string(),
                    field: "干员名称".to_string(),
                    text: name.clone(),
                });
                if let Some(desc) = info.get("description").and_then(Value::as_str) {
                    if !desc.is_empty() {
                        records.push(OperatorSearchRecord {
                            operator: name.clone(),
                            category: "basic".to_string(),
                            field: "攻击属性".to_string(),
                            text: strip_wikitext(desc),
                        });
                    }
                }
                if let Some(hb) = handbook
                    .pointer("/handbookDict")
                    .and_then(Value::as_object)
                    .and_then(|d| d.get(char_id))
                {
                    for story in hb
                        .get("storyTextAudio")
                        .and_then(Value::as_array)
                        .map(Vec::as_slice)
                        .unwrap_or(&[])
                    {
                        let title = story
                            .get("storyTitle")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        for s in story
                            .get("stories")
                            .and_then(Value::as_array)
                            .map(Vec::as_slice)
                            .unwrap_or(&[])
                        {
                            let text = s.get("storyText").and_then(Value::as_str).unwrap_or("");
                            if !text.is_empty() {
                                records.push(OperatorSearchRecord {
                                    operator: name.clone(),
                                    category: "archives".to_string(),
                                    field: title.to_string(),
                                    text: text.to_string(),
                                });
                            }
                        }
                    }
                }
                for v in charid_to_voices.get(char_id).into_iter().flatten() {
                    records.push(OperatorSearchRecord {
                        operator: name.clone(),
                        category: "voicelines".to_string(),
                        field: v
                            .get("voiceTitle")
                            .and_then(Value::as_str)
                            .unwrap_or("未知")
                            .to_string(),
                        text: v
                            .get("voiceText")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                    });
                }
            }
            Ok(records)
        },
        |records| records.len() as u64,
    )
}

/// `buildOperatorSearch`: Err carries the exact message text.
pub fn build_operator_search(
    view: &DataView,
    excel_path: &Path,
    pattern: &str,
    max_results: i64,
) -> Result<Value, String> {
    if let Some(err) = messages::validate_bounds("max_results", max_results, Some(1), Some(100)) {
        return Err(err);
    }
    if view.excel_root.is_none() {
        return Err(messages::excel_missing_message("干员", excel_path));
    }
    let regex = crate::text::regex_compat::JsRegex::compile(pattern)
        .map_err(|e| messages::regex_error_message(&e))?;
    let records = operator_search_records(view)?;
    let mut results: Vec<Value> = Vec::new();
    for record in records.iter() {
        if regex.is_match(&record.text)? {
            results.push(json!({
                "operator": record.operator,
                "category": record.category,
                "field": record.field,
                "text": record.text,
            }));
            if results.len() as i64 >= max_results {
                break;
            }
        }
    }
    let total = results.len();
    Ok(json!({
        "scope": "operators",
        "pattern": pattern,
        "total": total,
        "results": results,
    }))
}

pub fn render_operator_search(data: &Value) -> String {
    let pattern = data["pattern"].as_str().unwrap_or("");
    let results = data["results"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if results.is_empty() {
        return format!("未找到匹配 '{pattern}' 的干员数据。");
    }
    let mut blocks = vec![format!(
        "# 搜索 \"{}\" 的结果（共 {} 条）",
        pattern,
        data["total"].as_i64().unwrap_or(0)
    )];
    for r in results {
        blocks.push(format!(
            "\n---\n\n[operators/{}/{}]\n匹配：{}\n{}",
            r["category"].as_str().unwrap_or(""),
            r["operator"].as_str().unwrap_or(""),
            r["field"].as_str().unwrap_or(""),
            r["text"].as_str().unwrap_or("")
        ));
    }
    blocks.join("")
}

/// Dispatch across the searchable data scopes.
pub fn build_search(
    view: &DataView,
    excel_path: &Path,
    scope: &str,
    pattern: &str,
    max_results: i64,
    path_prefix: Option<&str>,
) -> Result<Value, String> {
    if scope == "modes" {
        return crate::domain::modes::build_mode_search(view, pattern, max_results, path_prefix);
    }
    if path_prefix.is_some_and(|prefix| !prefix.trim().is_empty()) {
        return Err("path_prefix 仅适用于 scope=modes。".into());
    }
    // Without an Excel root the domain builders supply the configured
    // missing-data message, even if a compiled DB advertises derived data.
    if let (Some(_), Some(db)) = (&view.excel_root, &view.database) {
        if matches!(
            scope,
            "operators" | "enemies" | "stages" | "items" | "building_skills" | "skills"
        ) && db.derived_ready()
            && db
                .metadata(&format!("search_unavailable:{scope}"))?
                .as_deref()
                != Some("1")
        {
            if let Some(error) =
                messages::validate_bounds("max_results", max_results, Some(1), Some(100))
            {
                return Err(error);
            }
            return database_search(db, scope, pattern, max_results);
        }
    }
    match scope {
        "operators" => build_operator_search(view, excel_path, pattern, max_results),
        "enemies" => {
            crate::domain::enemy::build_enemy_search(view, excel_path, pattern, max_results)
        }
        "stages" => {
            crate::domain::stage::build_stage_search(view, excel_path, pattern, max_results)
        }
        "items" => crate::domain::item::build_item_search(view, excel_path, pattern, max_results),
        "building_skills" => crate::domain::building::build_building_skill_search(
            view,
            excel_path,
            pattern,
            max_results,
        ),
        "skills" => {
            crate::domain::skill::build_skill_search(view, excel_path, pattern, max_results)
        }
        other => Err(unsupported_scope(other)),
    }
}

fn unsupported_scope(scope: &str) -> String {
    format!("不支持的搜索域：'{scope}'。可选：operators、enemies、stages、items、building_skills、skills、modes。")
}

pub fn render_search(data: &Value) -> String {
    match data["scope"].as_str().unwrap_or_default() {
        "operators" => render_operator_search(data),
        "enemies" => crate::domain::enemy::render_enemy_search(data),
        "stages" => crate::domain::stage::render_stage_search(data),
        "items" => crate::domain::item::render_item_search(data),
        "building_skills" => crate::domain::building::render_building_skill_search(data),
        "skills" => crate::domain::skill::render_skill_search(data),
        "modes" => crate::domain::modes::render_mode_search(data),
        other => unsupported_scope(other),
    }
}

pub fn sqlite_export(view: &DataView) -> Result<Vec<(String, Value)>, String> {
    Ok(operator_search_records(view)?
        .iter()
        .map(|r| {
            (
                r.text.clone(),
                json!({"operator":r.operator,"category":r.category,"field":r.field,"text":r.text}),
            )
        })
        .collect())
}

fn database_search(
    db: &crate::storage::sqlite::GameDb,
    scope: &str,
    pattern: &str,
    max_results: i64,
) -> Result<Value, String> {
    let regex = crate::text::regex_compat::JsRegex::compile(pattern)
        .map_err(|e| crate::domain::messages::regex_error_message(&e))?;
    let connection = db.search_connection()?;
    let mut results = Vec::new();
    let mut statement=connection.prepare_cached("SELECT first_ordinal,last_ordinal,payload FROM search_blocks WHERE scope=?1 ORDER BY block").map_err(|e| e.to_string())?;
    let mut blocks = statement.query([scope]).map_err(|e| e.to_string())?;
    'blocks: while let Some(block) = blocks.next().map_err(|e| e.to_string())? {
        crate::text::cancellation::check()?;
        if !regex.may_match_bytes(
            block
                .get_ref(2)
                .map_err(|e| e.to_string())?
                .as_blob()
                .map_err(|e| e.to_string())?,
        ) {
            continue;
        }
        let first: i64 = block.get(0).map_err(|e| e.to_string())?;
        let last: i64 = block.get(1).map_err(|e| e.to_string())?;
        let mut entries=connection.prepare_cached("SELECT text,payload FROM searches WHERE scope=?1 AND ordinal BETWEEN ?2 AND ?3 ORDER BY ordinal").map_err(|e| e.to_string())?;
        let mut rows = entries
            .query(rusqlite::params![scope, first, last])
            .map_err(|e| e.to_string())?;
        while let Some(row) = rows.next().map_err(|e| e.to_string())? {
            crate::text::cancellation::check()?;
            let text = row
                .get_ref(0)
                .map_err(|e| e.to_string())?
                .as_str()
                .map_err(|e| e.to_string())?;
            if regex.is_match(text)? {
                results.push(
                    serde_json::from_str::<Value>(
                        row.get_ref(1)
                            .map_err(|e| e.to_string())?
                            .as_str()
                            .map_err(|e| e.to_string())?,
                    )
                    .map_err(|e| e.to_string())?,
                );
                if results.len() as i64 >= max_results {
                    break 'blocks;
                }
            }
        }
    }
    Ok(serde_json::json!({"scope":scope,"pattern":pattern,"total":results.len(),"results":results}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::sqlite::{GameDb, CONTRACT};

    fn database(setup: impl FnOnce(&rusqlite::Connection)) -> (std::path::PathBuf, DataView) {
        let root = std::env::temp_dir().join(format!("prts-search-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let file = root.join("data.sqlite");
        let db = rusqlite::Connection::open(&file).unwrap();
        db.execute_batch(include_str!("../../contracts/sqlite-schema-v1.sql"))
            .unwrap();
        for (key, value) in [
            ("sources_complete", "1"),
            ("derived_complete", "1"),
            ("contract", CONTRACT),
            ("index_version", "1"),
            ("language", "zh_CN"),
        ] {
            db.execute("INSERT INTO meta VALUES(?1,?2)", [key, value])
                .unwrap();
        }
        setup(&db);
        drop(db);
        let view =
            DataView::from_database(GameDb::open(&file).unwrap(), root.clone(), root.clone())
                .unwrap();
        (root, view)
    }

    #[test]
    fn sqlite_building_fallback_uses_entities_and_preserves_name_and_phase_order() {
        let (root, view) = database(|db| {
            // Only the derived tables contain usable data. Reading either raw
            // source blob would fail, exposing an accidental full table parse.
            db.execute_batch(r#"
                INSERT INTO meta VALUES ('excel_available','1'),('search_unavailable:building_skills','1');
                INSERT INTO source_blobs VALUES ('unused',0,X'');
                INSERT INTO sources VALUES ('excel','character_table.json','unused'),('excel','building_data.json','unused');
                INSERT INTO names VALUES ('character_table','甲','char_a',2),('character_table','乙','char_b',1);
                INSERT INTO entities VALUES
                ('building_data','chars','char_a',0,'{"buffChar":[{"buffData":[{"buffId":"b","cond":{"phase":"PHASE_0"}},{"buffId":"a","cond":{"phase":"PHASE_1"}},{"buffId":"b","cond":{"phase":"PHASE_1"}}]}]}',NULL),
                ('building_data','chars','char_b',1,'{"buffChar":[{"buffData":[{"buffId":"b"}]}]}',NULL),
                ('building_data','buffs','a',0,'{"buffName":"A","roomType":"CONTROL"}',NULL),
                ('building_data','buffs','b',1,'{"buffName":"B","roomType":"POWER"}',NULL);
            "#).unwrap();
        });
        {
            let token = Arc::new(std::sync::atomic::AtomicBool::new(true));
            let _scope = crate::text::cancellation::Scope::enter(token);
            let db = view.database().unwrap();
            assert_eq!(
                db.entity_map("building_data", "chars", None, None)
                    .unwrap_err(),
                crate::text::cancellation::check().unwrap_err()
            );
        }
        let data = build_search(&view, &root, "building_skills", ".", 10, None).unwrap();
        assert_eq!(
            data["results"],
            json!([
                {"operator":"乙","skill":"B","room":"发电站","unlock":"","text":""},
                {"operator":"甲","skill":"A","room":"控制中枢","unlock":"精英1","text":""},
            ])
        );
        let one = crate::domain::building::building_skills_for(&view, "char_a").unwrap();
        assert_eq!(one[0]["name"], "A");
        assert!(!view.datasets.is_loaded("operator:character_table"));
        drop(view);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn sqlite_skill_fallback_accepts_older_roots_without_optional_tables() {
        let (root, view) = database(|db| {
            db.execute_batch(
                "INSERT INTO meta VALUES ('excel_available','1'),
                ('search_unavailable:building_skills','1'),('search_unavailable:skills','1')",
            )
            .unwrap();
        });
        for scope in ["skills", "building_skills"] {
            assert_eq!(
                build_search(&view, &root, scope, ".", 1, None).unwrap()["total"],
                0
            );
        }
        assert!(view.datasets.is_loaded("skill:skill_search_records"));
        assert!(view.datasets.is_loaded("building:building_skill_records"));
        drop(view);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn sqlite_skill_search_distinguishes_absent_root_and_optional_files() {
        let (root, mut view) = database(|_| {});
        let target = Path::new("configured");
        for (scope, label) in [("skills", "战斗技能"), ("building_skills", "基建技能")] {
            assert_eq!(
                build_search(&view, target, scope, "[", 1, None).unwrap_err(),
                messages::excel_missing_message(label, target)
            );
            assert_eq!(
                build_search(&view, target, scope, ".", 0, None).unwrap_err(),
                "max_results 必须 >= 1。"
            );
        }
        view.excel_root = Some(root.clone());
        for scope in ["skills", "building_skills"] {
            assert_eq!(
                build_search(&view, target, scope, ".", 1, None).unwrap()["total"],
                0
            );
        }
        assert_eq!(crate::domain::skill::build_operator_skills(&view, target, "测试").unwrap_err(),
            format!("战斗技能数据文件不存在：{}。数据目录可能为空，或挂载路径有误（GAMEDATA_PATH 应指向游戏数据根目录）。",
                root.join("skill_table.json").display()));
        drop(view);
        std::fs::remove_dir_all(root).unwrap();
    }
}
