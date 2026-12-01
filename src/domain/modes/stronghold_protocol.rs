//! Stronghold Protocol formal-season stage projection.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::app::DataView;
use crate::domain::stage::stages_map;

use super::tree::{ModeDirectory, ModeEntry, ModeTree};
use super::{
    deserialize_null_default, read_mode_table, ModeEntryDetail, ModeLink, ModeLinkTarget,
    ModeNodeSummary, ModeProvider, ModeSearchRecord, MountedMode,
};

pub(super) struct StrongholdProtocol;

impl ModeProvider for StrongholdProtocol {
    fn mount_id(&self) -> &'static str {
        "stronghold_protocol"
    }

    fn display_name(&self) -> &'static str {
        "卫戍协议"
    }

    fn load(&self, view: &DataView) -> Result<Option<Arc<dyn MountedMode>>, String> {
        let Some(table) = read_mode_table::<ActivityTable>(view, "activity_table.json")? else {
            return Ok(None);
        };
        let Some(mut seasons) = table.activity.and_then(|activity| activity.seasons) else {
            return Ok(None);
        };
        seasons.remove("act1vautochess");
        if seasons.is_empty() {
            return Ok(None);
        }

        let mut tree = ModeTree::new(self.mount_id(), self.display_name());
        for (season_id, season) in seasons {
            let name = table
                .basic_info
                .get(&season_id)
                .and_then(|info| info.name.as_deref())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| self.display_name());
            let season_name = format!("{name} ({season_id})");
            let dir = tree.root.add_dir(&season_id, &season_name, None)?;
            self.add_stages(dir, &season_name, season, &mut tree.records)?;
        }
        Ok(Some(Arc::new(tree)))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActivityTable {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    basic_info: BTreeMap<String, ActivityInfo>,
    activity: Option<ActivityBlocks>,
}

#[derive(Deserialize)]
struct ActivityInfo {
    name: Option<String>,
}

#[derive(Deserialize)]
struct ActivityBlocks {
    #[serde(rename = "AUTOCHESS_SEASON")]
    seasons: Option<BTreeMap<String, Season>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Season {
    stage_datas_dict: BTreeMap<String, StageData>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    mode_data_dict: BTreeMap<String, ModeData>,
}

#[derive(Deserialize)]
struct StageData {
    weight: i64,
    mode: Vec<String>,
}

#[derive(Deserialize)]
struct ModeData {
    name: Option<String>,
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

impl StrongholdProtocol {
    fn add_stages(
        &self,
        season_dir: &mut ModeDirectory<Stage>,
        season_name: &str,
        season: Season,
        records: &mut Vec<ModeSearchRecord>,
    ) -> Result<(), String> {
        let dir = season_dir.add_dir("stages", "关卡", None)?;
        for (id, data) in season.stage_datas_dict {
            let modes = data
                .mode
                .into_iter()
                .map(|id| {
                    let name = season
                        .mode_data_dict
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
            let text = stage.summary();
            let mount_name = self.display_name();
            records.push(ModeSearchRecord {
                path: dir.child_path(&id),
                name: id.clone(),
                topic: season_name.into(),
                category: "stages",
                search_text: format!(
                    "{mount_name} {season_name} 关卡 {id} {text} {season_name} {mount_name}"
                ),
                text,
            });
            dir.add_entry(&id, id.clone(), season_name.into(), stage)?;
        }
        Ok(())
    }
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
