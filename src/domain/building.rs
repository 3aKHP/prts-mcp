//! Base-skill (基建技能) data reader — port of TS `data/building.ts`.

use std::path::Path;
use std::sync::Arc;

use serde_json::{json, Value};

use crate::domain::messages;
use crate::domain::operator::phase_zh;
use crate::domain::view::DataView;
use crate::storage::projection::Projection;

const ROOM_ZH: &[(&str, &str)] = &[
    ("CONTROL", "控制中枢"),
    ("POWER", "发电站"),
    ("MANUFACTURE", "制造站"),
    ("TRADING", "贸易站"),
    ("WORKSHOP", "加工站"),
    ("TRAINING", "训练室"),
    ("DORMITORY", "宿舍"),
    ("HIRE", "人力办公室"),
    ("MEETING", "会客室"),
];

/// Whether building_data.json exists in the effective excel store.
pub fn has_building_data(view: &DataView) -> bool {
    view.has_excel_file("building_data.json").unwrap_or(false)
}

fn building_table(view: &DataView) -> Result<Arc<Value>, String> {
    view.datasets.get_or_load_counted(
        "building:building_table",
        || {
            view.require_excel_file("building_data.json")
                .map_err(|e| e.message("基建技能"))?
                .read_json_projected(
                    "building_data.json",
                    Projection::Fields(&[("chars", Projection::All), ("buffs", Projection::All)]),
                )
                .map_err(|e| e.to_string())
        },
        |raw| {
            raw.get("buffs")
                .and_then(Value::as_object)
                .map_or(0, |m| m.len() as u64)
        },
    )
}

fn clean_description(desc: &str) -> String {
    if desc.is_empty() {
        return String::new();
    }
    // `<[^>]+>` removal + trim.
    let stripped = crate::text::sanitizer::strip_html_tags(desc);
    stripped.trim().to_string()
}

fn phase_rank(buff_data: &Value) -> i64 {
    let phase = buff_data
        .pointer("/cond/phase")
        .and_then(Value::as_str)
        .unwrap_or("");
    phase
        .strip_prefix("PHASE_")
        .and_then(|n| n.parse::<i64>().ok())
        .unwrap_or(-1)
}

/// An operator's base skills, highest phase per buff slot (payload field
/// order: name, room, description, unlock).
pub fn building_skills_for(view: &DataView, char_id: &str) -> Result<Vec<Value>, String> {
    let table = building_table_for(view, Some(char_id))?;
    skills_from_table(&table, char_id)
}

// Point lookups need only the requested operator's buffs. A cross-operator
// search reads each bucket once and uses the folded name index for ordering.
fn building_table_for(view: &DataView, char_id: Option<&str>) -> Result<Arc<Value>, String> {
    let Some(db) = view.database() else {
        return building_table(view);
    };
    let chars = db.entity_map("building_data", "chars", char_id, None)?;
    let buffs = if let Some(id) = char_id {
        let mut buffs = serde_json::Map::new();
        if let Some(entry) = chars.get(id) {
            for best in best_buffs(entry) {
                if let Some(key) = best.get("buffId").and_then(Value::as_str) {
                    if let Some(value) = db.entity("building_data", "buffs", key)? {
                        buffs.insert(key.into(), value);
                    }
                }
            }
        }
        buffs
    } else {
        db.entity_map("building_data", "buffs", None, None)?
    };
    Ok(Arc::new(Value::Object(serde_json::Map::from_iter([
        ("chars".into(), Value::Object(chars)),
        ("buffs".into(), Value::Object(buffs)),
    ]))))
}

// Preserve the first entry on ties, as in the original phase comparison.
fn best_buffs(entry: &Value) -> impl Iterator<Item = &Value> {
    entry
        .get("buffChar")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|slot| {
            slot.get("buffData")?
                .as_array()?
                .iter()
                .min_by_key(|data| std::cmp::Reverse(phase_rank(data)))
        })
}

fn skills_from_table(table: &Value, char_id: &str) -> Result<Vec<Value>, String> {
    if !table.is_object() {
        return Err("building_data.json 顶层不是 JSON 对象".to_string());
    }
    let chars = table.get("chars").and_then(Value::as_object);
    let buffs = table.get("buffs").and_then(Value::as_object);
    let Some(entry) = chars.and_then(|c| c.get(char_id)) else {
        return Ok(Vec::new());
    };
    let mut skills = Vec::new();
    for best in best_buffs(entry) {
        let buff_id = best.get("buffId").and_then(Value::as_str).unwrap_or("");
        let Some(buff) = buffs.and_then(|b| b.get(buff_id)) else {
            continue;
        };
        let room_raw = buff.get("roomType").and_then(Value::as_str).unwrap_or("");
        let phase = best
            .pointer("/cond/phase")
            .and_then(Value::as_str)
            .unwrap_or("");
        let room = ROOM_ZH
            .iter()
            .find(|(k, _)| *k == room_raw)
            .map(|(_, v)| v.to_string())
            .unwrap_or_else(|| room_raw.to_string());
        skills.push(json!({
            "name": buff.get("buffName").and_then(Value::as_str).unwrap_or(""),
            "room": room,
            "description": clean_description(buff.get("description").and_then(Value::as_str).unwrap_or("")),
            "unlock": phase_zh(phase),
        }));
    }
    Ok(skills)
}

// ---------------------------------------------------------------------------
// Cross-operator search (search tool's building_skills scope)
// ---------------------------------------------------------------------------

fn building_skill_records(view: &DataView) -> Result<Arc<Vec<Value>>, String> {
    view.datasets.get_or_load_counted(
        "building:building_skill_records",
        || {
            if !view.has_excel_file("building_data.json")? {
                // Older data roots lack building_data.json: the scope reports no
                // matches rather than a data error.
                return Ok(Vec::new());
            }
            if view.database.is_some() {
                view.require_excel_file("character_table.json")
                    .map_err(|e| e.message("干员"))?;
            }
            let names = crate::domain::operator::name_to_char_id(view)?;
            let table = building_table_for(view, None)?;
            let mut records = Vec::new();
            for (name, char_id) in names.iter() {
                crate::text::cancellation::check()?;
                for s in skills_from_table(&table, char_id)? {
                    records.push(json!({
                        "operator": name,
                        "skill": s["name"],
                        "room": s["room"],
                        "unlock": s["unlock"],
                        "text": s["description"],
                    }));
                }
            }
            Ok(records)
        },
        |records| records.len() as u64,
    )
}

/// `buildBuildingSkillSearch`: Err carries the exact message text.
pub fn build_building_skill_search(
    view: &DataView,
    excel_path: &Path,
    pattern: &str,
    max_results: i64,
) -> Result<Value, String> {
    if let Some(err) = messages::validate_bounds("max_results", max_results, Some(1), Some(100)) {
        return Err(err);
    }
    if view.excel_root.is_none() {
        return Err(messages::excel_missing_message("基建技能", excel_path));
    }
    let regex = crate::text::regex_compat::JsRegex::compile(pattern)
        .map_err(|e| messages::regex_error_message(&e))?;

    let records = building_skill_records(view)?;
    let mut results: Vec<Value> = Vec::new();
    for record in records.iter() {
        let haystack = format!(
            "{} {} {}",
            record["skill"].as_str().unwrap_or(""),
            record["room"].as_str().unwrap_or(""),
            record["text"].as_str().unwrap_or("")
        );
        if regex.is_match(&haystack)? {
            results.push(record.clone());
            if results.len() as i64 >= max_results {
                break;
            }
        }
    }
    let total = results.len();
    Ok(json!({
        "scope": "building_skills",
        "pattern": pattern,
        "total": total,
        "results": results,
    }))
}

pub fn render_building_skill_search(data: &Value) -> String {
    let pattern = data["pattern"].as_str().unwrap_or("");
    let results = data["results"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if results.is_empty() {
        return format!("未找到匹配 '{pattern}' 的干员基建技能。");
    }
    let mut lines = vec![format!(
        "# 搜索 \"{}\" 的结果（共 {} 条）",
        pattern,
        data["total"].as_i64().unwrap_or(0)
    )];
    for r in results {
        lines.push(format!(
            "- **{}**｜{}（{}，{}解锁）：{}",
            r["operator"].as_str().unwrap_or(""),
            r["skill"].as_str().unwrap_or(""),
            r["room"].as_str().unwrap_or(""),
            r["unlock"].as_str().unwrap_or(""),
            r["text"].as_str().unwrap_or("")
        ));
    }
    lines.join("\n")
}

pub fn sqlite_export(view: &DataView) -> Result<Vec<(String, Value)>, String> {
    Ok(building_skill_records(view)?
        .iter()
        .map(|r| {
            (
                format!(
                    "{} {} {}",
                    r["skill"].as_str().unwrap_or(""),
                    r["room"].as_str().unwrap_or(""),
                    r["text"].as_str().unwrap_or("")
                ),
                r.clone(),
            )
        })
        .collect())
}
