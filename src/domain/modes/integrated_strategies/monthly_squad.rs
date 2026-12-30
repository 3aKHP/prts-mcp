//! Monthly squads and direct links to operators and archived conversations.

use std::collections::BTreeMap;
use std::fmt::Write;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::domain::operator::{character_for, resolve_char_id};

use super::{
    append_heading, append_text, deserialize_null_default, story_link, DataView, ModeEntryDetail,
    ModeLink, ModeLinkTarget, ModeNodeSummary, RoguelikeEntry, TopicMount,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct MonthlySquad {
    id: String,
    team_name: String,
    team_sub_name: Option<String>,
    team_year: Option<String>,
    team_month: Option<String>,
    team_des: Option<String>,
    zone_id: Option<String>,
    chat_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    team_chars: Vec<TeamChar>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TeamChar {
    #[serde(skip)]
    name: Option<String>,
    team_char_id: String,
}

#[derive(Default, Deserialize)]
pub(super) struct ChatArchive {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    chat: BTreeMap<String, ChatList>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatList {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    chat_item_list: Vec<Chat>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
struct Chat {
    floor: i64,
    chat_zone_id: Option<String>,
    chat_desc: Option<String>,
    chat_story_id: Option<String>,
}

pub(super) struct MonthlySquadEntry {
    squad: MonthlySquad,
    chats: Vec<Chat>,
}

pub(super) fn mount(
    topic: &mut TopicMount<'_>,
    squads: BTreeMap<String, MonthlySquad>,
    archive: ChatArchive,
    view: &DataView,
) -> Result<(), String> {
    if squads.is_empty() {
        return Ok(());
    }
    let mut dir = topic.category("monthly_squad", "月度小队", Some("Monthly Squad"))?;
    for mut squad in squads.into_values() {
        let id = squad.id.clone();
        let name = squad.team_name.clone();
        let mut description = squad.team_des.clone().unwrap_or_default();
        if let Some(subtitle) = squad
            .team_sub_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            let _ = write!(description, " · {subtitle}");
        }
        for member in &mut squad.team_chars {
            let id = &member.team_char_id;
            member.name = match character_for(view, Some(id)) {
                Ok(chars) => chars
                    .get(id)
                    .and_then(|c| c.get("name"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned),
                Err(err) if crate::text::cancellation::check().is_err() => return Err(err),
                Err(_) => None,
            };
            if let Some(label) = &member.name {
                let _ = write!(description, " · {label} ({id})");
            } else {
                let _ = write!(description, " · {id}");
            }
        }
        let chats = squad
            .chat_id
            .as_ref()
            .and_then(|id| archive.chat.get(id))
            .map(|list| list.chat_item_list.clone())
            .unwrap_or_default();
        dir.add_entry(
            &id,
            &name,
            Some(description.trim_start_matches(" · ")),
            RoguelikeEntry::MonthlySquad(MonthlySquadEntry { squad, chats }),
        )?;
    }
    Ok(())
}

impl MonthlySquadEntry {
    pub(super) fn detail(&self, view: &DataView, summary: &ModeNodeSummary) -> ModeEntryDetail {
        let squad = &self.squad;
        let operators: Vec<_> = squad
            .team_chars
            .iter()
            .map(|op| op.team_char_id.as_str())
            .collect();
        let mut body = String::new();
        append_text(&mut body, "副标题", squad.team_sub_name.as_deref());
        append_text(&mut body, "年份", squad.team_year.as_deref());
        append_text(&mut body, "月份", squad.team_month.as_deref());
        append_text(&mut body, "描述", squad.team_des.as_deref());
        append_text(&mut body, "区域", squad.zone_id.as_deref());

        let mut links = operator_links(view, &squad.team_chars);
        if !self.chats.is_empty() {
            let store = view.story_store();
            append_heading(&mut body, "小队通讯");
            for chat in &self.chats {
                let label = format!("第 {} 层通讯", chat.floor);
                append_text(
                    &mut body,
                    &label,
                    chat.chat_desc.as_deref().or(chat.chat_zone_id.as_deref()),
                );
                if let Some(id) = chat
                    .chat_story_id
                    .as_deref()
                    .filter(|id| !id.trim().is_empty())
                {
                    links.push(story_link(
                        store.as_ref(),
                        "monthly_squad_chat",
                        id,
                        Some(&label),
                    ));
                }
            }
        }

        ModeEntryDetail {
            summary: summary.clone(),
            fields: json!({
                "id": squad.id,
                "sub_name": squad.team_sub_name,
                "year": squad.team_year,
                "month": squad.team_month,
                "description": squad.team_des,
                "zone_id": squad.zone_id,
                "chat_id": squad.chat_id,
                "operators": operators,
                "chats": self.chats,
            }),
            body,
            links,
        }
    }
}

fn operator_links(view: &DataView, operators: &[TeamChar]) -> Vec<ModeLink> {
    operators
        .iter()
        .map(|member| {
            let id = member.team_char_id.as_str();
            let name = member.name.as_deref();
            let target = name
                .filter(|name| {
                    id.starts_with("char_")
                        && resolve_char_id(view, name).ok().flatten().as_deref() == Some(id)
                })
                .map(|name| ModeLinkTarget {
                    tool: "get_operator_basic_info",
                    args: json!({"name": name}),
                });
            ModeLink::direct("squad_operator", id, name, target)
        })
        .collect()
}
