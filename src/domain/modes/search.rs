//! In-memory regex search over the current snapshot's mounted providers.

use std::fmt::Write;

use serde_json::{json, Value};

use crate::domain::messages;
use crate::domain::view::DataView;
use crate::text::{cancellation, regex_compat::JsRegex};

use super::{append_mount_warning, find_mount, normalize_path, visit_mounts, ModeNodeType};

pub fn build_mode_search(
    view: &DataView,
    pattern: &str,
    max_results: i64,
    path_prefix: Option<&str>,
) -> Result<Value, String> {
    if let Some(error) = messages::validate_bounds("max_results", max_results, Some(1), Some(100)) {
        return Err(error);
    }
    let segments = normalize_path(path_prefix)?;
    let prefix = format!("/{}", segments.join("/"));
    let regex = JsRegex::compile(pattern).map_err(|e| messages::regex_error_message(&e))?;
    let mut mounts = Vec::new();
    let (errors, sub_segments): (_, Vec<&str>) = if let Some((id, rest)) = segments.split_first() {
        mounts.extend(find_mount(view, id)?);
        (Vec::new(), rest.iter().map(String::as_str).collect())
    } else {
        (visit_mounts(view, |mode| mounts.push(mode)), Vec::new())
    };

    let mut results = Vec::new();
    'mounts: for mount in mounts {
        for record in mount.search_records_for(&sub_segments) {
            cancellation::check()?;
            if matches_prefix(&record.path, &prefix) && regex.is_match(&record.search_text)? {
                results.push(json!({
                    "path": record.path,
                    "type": ModeNodeType::Entry,
                    "name": record.name,
                    "topic": record.topic,
                    "category": record.category,
                    "text": record.text,
                }));
                if results.len() as i64 >= max_results {
                    break 'mounts;
                }
            }
        }
    }

    let mut data = json!({
        "scope": "modes",
        "pattern": pattern,
        "path_prefix": prefix,
        "total": results.len(),
        "results": results,
    });
    if !errors.is_empty() {
        data["errors"] = json!(errors);
    }
    Ok(data)
}

fn matches_prefix(path: &str, prefix: &str) -> bool {
    prefix == "/"
        || path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

pub fn render_mode_search(data: &Value) -> String {
    let pattern = data["pattern"].as_str().unwrap_or_default();
    let mut markdown = format!("# 玩法搜索「{pattern}」（共 {} 条）", data["total"]);
    if let Some(results) = data["results"].as_array() {
        for result in results {
            let name = result["name"].as_str().unwrap_or_default();
            let topic = result["topic"].as_str().unwrap_or_default();
            let path = result["path"].as_str().unwrap_or_default();
            let text = result["text"].as_str().unwrap_or_default();
            let _ = write!(markdown, "\n\n- **{name}** · {topic} · `{path}`");
            if !text.is_empty() {
                let _ = write!(markdown, "\n  {text}");
            }
        }
    }
    if let Some(errors) = data["errors"].as_array() {
        append_search_warnings(&mut markdown, errors);
    }
    markdown
}

pub(crate) fn mode_search_warning_summary(data: &Value) -> Option<String> {
    let errors = data["errors"].as_array()?;
    if errors.is_empty() {
        return None;
    }
    let mut summary = format!(
        "（结构化结果共 {} 条，详见 structuredContent）",
        data["total"]
    );
    append_search_warnings(&mut summary, errors);
    Some(summary)
}

fn append_search_warnings(markdown: &mut String, errors: &[Value]) {
    for error in errors {
        let path = error["path"].as_str().unwrap_or_default();
        let message = error["message"].as_str().unwrap_or_default();
        append_mount_warning(markdown, path, message);
    }
}

#[cfg(test)]
mod tests {
    use super::matches_prefix;

    #[test]
    fn prefix_matches_only_whole_segments() {
        assert!(matches_prefix("/mode/rogue_1/relic/x", "/"));
        assert!(matches_prefix("/mode/rogue_1/relic/x", "/mode/rogue_1"));
        assert!(matches_prefix("/mode/rogue_1", "/mode/rogue_1"));
        assert!(!matches_prefix("/mode/rogue_10/relic/x", "/mode/rogue_1"));
    }
}
