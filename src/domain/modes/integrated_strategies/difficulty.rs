//! Cross-theme difficulty entries keyed by the upstream mode and grade.

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{append_text, ModeEntryDetail, ModeNodeSummary, RoguelikeEntry, TopicMount};

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
pub(super) struct Difficulty {
    mode_difficulty: String,
    grade: i64,
    equivalent_grade: i64,
    #[serde(skip_serializing)]
    name: String,
    sub_name: Option<String>,
    score_factor: f64,
    can_unlock_item: bool,
    rule_desc: Option<String>,
    add_desc: Option<String>,
}

impl Difficulty {
    fn id(&self) -> String {
        format!(
            "{}_{}",
            self.mode_difficulty.to_ascii_lowercase(),
            self.grade
        )
    }

    pub(super) fn detail(&self, summary: &ModeNodeSummary) -> ModeEntryDetail {
        let mut fields = json!(self);
        fields["id"] = json!(self.id());
        let mut body = String::new();
        append_text(&mut body, "副标题", self.sub_name.as_deref());
        append_text(&mut body, "难度类型", Some(&self.mode_difficulty));
        append_text(&mut body, "等级", Some(&self.grade.to_string()));
        append_text(
            &mut body,
            "等效难度",
            Some(&self.equivalent_grade.to_string()),
        );
        append_text(&mut body, "得分倍率", Some(&self.score_factor.to_string()));
        append_text(
            &mut body,
            "可解锁道具",
            Some(if self.can_unlock_item { "是" } else { "否" }),
        );
        append_text(&mut body, "规则", self.rule_desc.as_deref());
        append_text(&mut body, "附加说明", self.add_desc.as_deref());
        ModeEntryDetail {
            summary: summary.clone(),
            fields,
            body,
            links: Vec::new(),
        }
    }
}

pub(super) fn mount(
    topic: &mut TopicMount<'_>,
    difficulties: Vec<Difficulty>,
) -> Result<(), String> {
    if difficulties.is_empty() {
        return Ok(());
    }
    let mut dir = topic.category("difficulty", "难度等级", Some("Difficulty"))?;
    for difficulty in difficulties {
        let id = difficulty.id();
        let name = difficulty.name.clone();
        let parts: Vec<_> = [
            difficulty.sub_name.as_deref(),
            difficulty.rule_desc.as_deref(),
            difficulty.add_desc.as_deref(),
        ]
        .into_iter()
        .flatten()
        .filter(|text| !text.is_empty())
        .collect();
        let summary = parts.join("\n");
        dir.add_entry(
            &id,
            &name,
            Some(&summary),
            RoguelikeEntry::Difficulty(difficulty),
        )?;
    }
    Ok(())
}
