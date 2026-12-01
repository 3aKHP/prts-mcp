//! Season weights and links to base stage records.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::app::DataView;
use crate::domain::stage::stages_map;

use super::super::{ModeEntryDetail, ModeLink, ModeLinkTarget, ModeNodeSummary};
use super::categories::Mode;
use super::{
    clean_text, deserialize_null_default, search_summary, ModeEntry, SeasonMount, StringList,
};

#[derive(Deserialize)]
pub(super) struct StageData {
    weight: i64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    mode: StringList,
}

#[derive(Serialize)]
struct Stage {
    stage_id: String,
    weight: i64,
    modes: Vec<StageMode>,
}

#[derive(Serialize)]
struct StageMode {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
}

pub(super) fn mount(
    season: &mut SeasonMount<'_>,
    stages: BTreeMap<String, StageData>,
    modes: &BTreeMap<String, Mode>,
) -> Result<(), String> {
    if stages.is_empty() {
        return Ok(());
    }
    let mut dir = season.category("stages", "关卡", "Stages")?;
    for (id, data) in stages {
        let modes = data
            .mode
            .0
            .into_iter()
            .map(|id| {
                let name = modes
                    .get(&id)
                    .and_then(|mode| mode.name.as_deref())
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned);
                StageMode { id, name }
            })
            .collect();
        let stage = Stage {
            stage_id: id.clone(),
            weight: data.weight,
            modes,
        };
        dir.add(
            &id,
            id.clone(),
            search_summary(&clean_text(&stage.summary())),
            stage,
        )?;
    }
    Ok(())
}

impl Stage {
    fn summary(&self) -> String {
        let weight = format!("权重：{}", self.weight);
        if self.modes.is_empty() {
            return weight;
        }
        let modes = self
            .modes
            .iter()
            .map(|mode| match &mode.name {
                Some(name) => format!("{name} (`{}`)", mode.id),
                None => format!("`{}`", mode.id),
            })
            .collect::<Vec<_>>()
            .join("、");
        format!("{weight} · 模式：{modes}")
    }
}

impl ModeEntry for Stage {
    fn detail(&self, view: &DataView, summary: &ModeNodeSummary) -> ModeEntryDetail {
        let id = &self.stage_id;
        let target = stages_map(view)
            .is_ok_and(|stages| stages.get(id).is_some_and(serde_json::Value::is_object))
            .then(|| ModeLinkTarget {
                tool: "get_stage_info",
                args: json!({"stage_id": id}),
            });
        ModeEntryDetail {
            summary: summary.clone(),
            fields: json!(self),
            body: self.summary(),
            links: vec![ModeLink::direct(
                "base_stage",
                id,
                Some("基础关卡档案"),
                target,
            )],
        }
    }
}
