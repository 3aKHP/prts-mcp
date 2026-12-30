//! Shared dictionaries enrich only the rows selected by the season.
use super::super::{ModeLink, ModeLinkTarget};
use super::categories::{append_field, yes_no};
use super::{
    clean_optional, deserialize_null_default, nonempty, search_summary, DataView, ModeEntry,
    ModeEntryDetail, ModeNodeSummary, Season, SeasonMount, StringList,
};
use crate::domain::enemy;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Metadata {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    version_info_dict: BTreeMap<String, Version>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    band_data_dict: BTreeMap<String, BandInfo>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    boss_info_dict: BTreeMap<String, BossInfo>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Version {
    version_id: Option<String>,
    activity_id: Option<String>,
    season_name: Option<String>,
    start_time: Option<i64>,
    end_time: Option<i64>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BandInfo {
    band_name: Option<String>,
    unlock_desc: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BossInfo {
    enemy_id: Option<String>,
    handbook_enemy_id: Option<String>,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
pub(super) struct Band {
    #[serde(skip_deserializing)]
    band_id: String,
    #[serde(skip_deserializing)]
    band_name: Option<String>,
    #[serde(skip_deserializing)]
    unlock_desc: Option<String>,
    band_type: Option<String>,
    master_victor_count: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    inactive_mode_id_list: StringList,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    relate_bond_list: StringList,
    sort_id: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    mode_type_list: StringList,
    band_desc: Option<String>,
    total_hp: Option<i64>,
    effect_id: Option<String>,
    victor_count: Option<i64>,
    band_reward_modulus: Option<f64>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
pub(super) struct Boss {
    #[serde(skip_deserializing)]
    boss_id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    blood_data_dict: BTreeMap<String, i64>,
    #[serde(skip_deserializing)]
    enemy_id: Option<String>,
    #[serde(skip_deserializing)]
    handbook_enemy_id: Option<String>,
    sort_id: Option<i64>,
    weight: Option<i64>,
    blood_point: Option<i64>,
    blood_point_normal: Option<i64>,
    blood_point_hard: Option<i64>,
    blood_point_abyss: Option<i64>,
    is_hiding_boss: Option<bool>,
}

fn mode_label(season: &Season, id: &str) -> String {
    season
        .mode_data_dict
        .get(id)
        .and_then(|m| clean_optional(m.name.clone()))
        .map_or_else(|| id.to_owned(), |name| format!("{name} ({id})"))
}
impl Metadata {
    pub(super) fn subtitle(&self, activity: &str, version: Option<&str>) -> Option<String> {
        let id = version?;
        let mut text = id.to_owned();
        if let Some(details) = self.version_details(activity, id) {
            text.push_str(&format!(" · {details}"));
        }
        Some(text)
    }

    pub(super) fn version_subtitle(
        &self,
        activity: &str,
        version: &str,
        is_default: bool,
    ) -> Option<String> {
        let mut parts = Vec::new();
        if is_default {
            parts.push("默认".to_owned());
        }
        if let Some(details) = self.version_details(activity, version) {
            parts.push(details);
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }

    fn version_details(&self, activity: &str, id: &str) -> Option<String> {
        let m = self.version_info_dict.get(id).filter(|v| {
            v.version_id.as_deref() == Some(id) && v.activity_id.as_deref() == Some(activity)
        })?;
        let mut parts = Vec::new();
        if let Some(name) = clean_optional(m.season_name.clone()) {
            parts.push(name);
        }
        if let (Some(a), Some(b)) = (m.start_time, m.end_time) {
            parts.push(format!("Unix {a}–{b}"));
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }
    pub(super) fn mount(
        &self,
        mount: &mut SeasonMount<'_>,
        season: &mut Season,
        view: &DataView,
    ) -> Result<(), String> {
        let effects = &season.effect_info_data_dict;
        mount.mount_text(
            ("bands", "策略", "Strategies"),
            std::mem::take(&mut season.band_data_list_dict),
            |id, row| {
                row.band_id = id.into();
                row.band_desc = clean_optional(row.band_desc.take());
                let name = row
                    .effect_id
                    .as_ref()
                    .and_then(|id| effects.get(id))
                    .and_then(|effect| clean_optional(effect.effect_name.clone()))
                    .unwrap_or_else(|| id.into());
                let mut body = row.band_desc.clone().unwrap_or_default();
                if let Some(meta) = self.band_data_dict.get(id) {
                    row.band_name = clean_optional(meta.band_name.clone());
                    row.unlock_desc = clean_optional(meta.unlock_desc.clone());
                }
                append_field(&mut body, "策略干员", row.band_name.as_deref());
                append_field(&mut body, "解锁条件", row.unlock_desc.as_deref());
                append_field(&mut body, "策略类型", row.band_type.as_deref());
                append_field(
                    &mut body,
                    "禁用模式",
                    nonempty(Some(
                        &row.inactive_mode_id_list
                            .0
                            .iter()
                            .map(|id| mode_label(season, id))
                            .collect::<Vec<_>>()
                            .join("、"),
                    )),
                );
                append_field(
                    &mut body,
                    "关联盟约",
                    nonempty(Some(&row.relate_bond_list.0.join("、"))),
                );
                append_field(&mut body, "精通胜利次数", row.master_victor_count);
                append_field(&mut body, "初始生命值", row.total_hp);
                append_field(
                    &mut body,
                    "适用模式",
                    nonempty(Some(&row.mode_type_list.0.join("、"))),
                );
                append_field(&mut body, "胜利次数", row.victor_count);
                append_field(&mut body, "奖励倍率", row.band_reward_modulus);
                (name, body)
            },
        )?;

        if season.boss_info_dict.is_empty() {
            return Ok(());
        }
        let mut dir = mount.category("bosses", "首领", "Bosses")?;
        for (id, mut row) in std::mem::take(&mut season.boss_info_dict) {
            row.boss_id = id.clone();
            let mut body = String::new();
            append_field(&mut body, "权重", row.weight);
            append_field(&mut body, "生命值", row.blood_point);
            append_field(&mut body, "普通生命值", row.blood_point_normal);
            append_field(&mut body, "困难生命值", row.blood_point_hard);
            append_field(&mut body, "深渊生命值", row.blood_point_abyss);
            append_field(&mut body, "隐藏首领", row.is_hiding_boss.map(yes_no));

            if let Some(meta) = self.boss_info_dict.get(&id) {
                row.enemy_id = meta.enemy_id.clone().filter(|v| !v.is_empty());
                row.handbook_enemy_id = meta.handbook_enemy_id.clone().filter(|v| !v.is_empty());
            }
            let name = match row.handbook_enemy_id.as_deref() {
                Some(eid) => {
                    let book = match enemy::handbook(view) {
                        Ok(book) => Some(book),
                        Err(err) if crate::text::cancellation::check().is_err() => {
                            return Err(err);
                        }
                        Err(_) => None,
                    };
                    book.and_then(|book| {
                        let info = book.get("enemyData")?.get(eid)?;
                        if info.get("enemyId")?.as_str()? != eid {
                            return None;
                        }
                        nonempty(info.get("name")?.as_str()).map(str::to_owned)
                    })
                }
                None => None,
            };
            append_field(&mut body, "战斗敌人", row.enemy_id.as_deref());
            // Index all HP rows without copying the full table into each search result.
            let summary_end = body.len();
            let mut hp: Vec<_> = row.blood_data_dict.iter().collect();
            hp.sort_by_key(|(key, _)| {
                season
                    .mode_data_dict
                    .get(*key)
                    .and_then(|m| m.sort_id)
                    .unwrap_or(i64::MAX)
            });
            for (key, value) in hp {
                append_field(&mut body, &mode_label(season, key), Some(value));
            }
            dir.add_with_terms(
                &id,
                name.clone().unwrap_or_else(|| id.clone()),
                search_summary(&body[..summary_end]),
                Some(&search_summary(&body)),
                BossEntry { row, body, name },
            )?;
        }
        Ok(())
    }
}

struct BossEntry {
    row: Boss,
    body: String,
    name: Option<String>,
}
impl ModeEntry for BossEntry {
    fn detail(&self, view: &DataView, summary: &ModeNodeSummary) -> ModeEntryDetail {
        let mut links = Vec::new();
        if let Some(id) = &self.row.handbook_enemy_id {
            let target = self
                .name
                .as_deref()
                .filter(|name| {
                    enemy::resolve_enemy_id(view, name).ok().flatten().as_ref() == Some(id)
                })
                .map(|name| ModeLinkTarget {
                    tool: "get_enemy_info",
                    args: json!({"name":name}),
                });
            links.push(ModeLink::direct(
                "handbook_enemy",
                id,
                self.name.as_deref(),
                target,
            ));
        }
        ModeEntryDetail {
            summary: summary.clone(),
            fields: json!(self.row),
            body: self.body.clone(),
            links,
        }
    }
}
