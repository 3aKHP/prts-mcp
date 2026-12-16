//! Endings and archive notes with snapshot-verified story links.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{
    append_heading, append_text, deserialize_null_default, story_link, strip_html_tags, DataView,
    ModeEntryDetail, ModeNodeSummary, RoguelikeEntry, TopicMount,
};

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
pub(super) struct Ending {
    id: String,
    #[serde(skip_serializing)]
    name: String,
    desc: Option<String>,
    change_ending_desc: Option<String>,
    boss_icon_id: Option<String>,
}

#[derive(Default, Deserialize)]
pub(super) struct EndbookCollection {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    endbook: BTreeMap<String, Endbook>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
pub(super) struct Endbook {
    end_id: String,
    #[serde(skip_serializing)]
    ending_id: String,
    title: String,
    has_avg: bool,
    avg_id: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_null_default",
        rename(deserialize = "clientEndbookItemDatas")
    )]
    endbook_items: Vec<EndbookItem>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
struct EndbookItem {
    #[serde(rename(deserialize = "endBookId"))]
    id: String,
    #[serde(rename(deserialize = "endbookName"))]
    name: String,
    unlock_desc: Option<String>,
    text_id: Option<String>,
}

pub(super) fn mount(
    topic: &mut TopicMount<'_>,
    endings: BTreeMap<String, Ending>,
    archive: EndbookCollection,
) -> Result<(), String> {
    let mut dir = topic.category("ending", "结局", None)?;
    let mut endbooks = HashMap::new();
    for endbook in archive.endbook.into_values() {
        let ending_id = endbook.ending_id.clone();
        if endbooks.insert(ending_id.clone(), endbook).is_some() {
            return Err(format!(
                "集成战略主题 {} 有重复结局手记：{ending_id}。",
                dir.topic_name
            ));
        }
    }
    for ending in endings.into_values() {
        let id = ending.id.clone();
        let name = ending.name.clone();
        let endbook = endbooks.remove(&id);
        let mut desc = ending.desc.clone().unwrap_or_default();
        if let Some(book) = &endbook {
            for note in &book.endbook_items {
                let _ = write!(desc, " · 手记 {} ({})", note.name, note.id);
            }
        }
        dir.add_entry(
            &id,
            &name,
            Some(desc.trim_start_matches(" · ")),
            RoguelikeEntry::Ending(ending, endbook),
        )?;
    }
    Ok(())
}

pub(super) fn detail(
    view: &DataView,
    summary: &ModeNodeSummary,
    ending: &Ending,
    endbook: Option<&Endbook>,
) -> ModeEntryDetail {
    let mut fields = json!(ending);
    let mut body = String::new();
    let mut links = Vec::new();
    append_text(&mut body, "结局描述", ending.desc.as_deref());
    append_text(&mut body, "结局变化", ending.change_ending_desc.as_deref());
    append_text(&mut body, "首领图标", ending.boss_icon_id.as_deref());
    if let Some(endbook) = endbook {
        fields["endbook"] = json!(endbook);
        let store = view.story_store();
        if let Some(id) = endbook
            .avg_id
            .as_deref()
            .filter(|id| endbook.has_avg && !id.trim().is_empty())
        {
            links.push(story_link(
                store.as_ref(),
                "ending_story",
                id,
                Some("结局剧情"),
            ));
        }
        append_heading(&mut body, &format!("结局手记 · {}", endbook.title));
        for item in &endbook.endbook_items {
            let _ = write!(body, "\n- {}", item.name);
            if let Some(desc) = item.unlock_desc.as_deref().filter(|desc| !desc.is_empty()) {
                let _ = write!(body, " · {}", strip_html_tags(desc));
            }
            if let Some(id) = item.text_id.as_deref().filter(|id| !id.trim().is_empty()) {
                links.push(story_link(
                    store.as_ref(),
                    "endbook_note",
                    id,
                    Some(&item.name),
                ));
            }
        }
    }
    ModeEntryDetail {
        summary: summary.clone(),
        fields,
        body,
        links,
    }
}
