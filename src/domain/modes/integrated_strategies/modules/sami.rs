//! Collapsal Paradigms, Foldartals and Anti-Interference in Expeditioner's Jǫklumarkar.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{deserialize_null_default, item_name, Item, Items, TopicMount};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Chaos {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    chaos_datas: BTreeMap<String, Paradigm>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
struct Paradigm {
    #[serde(rename(deserialize = "chaosId"))]
    id: String,
    level: i64,
    prev_chaos_id: Option<String>,
    next_chaos_id: Option<String>,
    #[serde(skip_serializing)]
    name: String,
    function_desc: Option<String>,
    desc: Option<String>,
}

impl Chaos {
    pub(super) fn mount(self, topic: &mut TopicMount<'_>) -> Result<(), String> {
        if self.chaos_datas.is_empty() {
            return Ok(());
        }
        let mut dir =
            topic.category("collapsal_paradigm", "坍缩范式", Some("Collapsal Paradigm"))?;
        for mut paradigm in self.chaos_datas.into_values() {
            let id = paradigm.id.clone();
            let name = std::mem::take(&mut paradigm.name);
            let level = format!("Lv.{}", paradigm.level);
            let summary = paradigm
                .function_desc
                .clone()
                .or_else(|| paradigm.desc.clone());
            dir.add_module_entry(
                &id,
                &name,
                Some(&level),
                summary.as_deref(),
                paradigm,
                &[
                    ("function_desc", "效果"),
                    ("desc", "描述"),
                    ("prev_chaos_id", "前一范式"),
                    ("next_chaos_id", "后一范式"),
                ],
            )?;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TotemBuff {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    totem_buff_datas: BTreeMap<String, Foldartal>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    sub_buffs: BTreeMap<String, Flair>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
struct Foldartal {
    #[serde(rename(deserialize = "totemId"))]
    id: String,
    color: String,
    pos: String,
    rhythm: Option<String>,
    normal_desc: Option<String>,
    synergy_desc: Option<String>,
    archive_desc: Option<String>,
    combine_group_name: Option<String>,
    #[serde(skip_deserializing)]
    usage: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
struct Flair {
    #[serde(rename(deserialize = "subBuffId"))]
    id: String,
    #[serde(skip_serializing)]
    name: String,
    desc: Option<String>,
    combined_desc: Option<String>,
    info: Option<String>,
}

impl TotemBuff {
    pub(super) fn mount(self, topic: &mut TopicMount<'_>, items: &Items) -> Result<(), String> {
        if self.totem_buff_datas.is_empty() && self.sub_buffs.is_empty() {
            return Ok(());
        }
        let mut dir = topic.category("foldartal", "密文板", Some("Foldartal"))?;
        for mut foldartal in self.totem_buff_datas.into_values() {
            let id = foldartal.id.clone();
            let item = items.get(&id);
            let name = item_name(item, &id);
            foldartal.usage = item.and_then(|item| item.usage.clone());
            let summary = item
                .and_then(Item::summary)
                .or(foldartal.archive_desc.as_deref())
                .or(foldartal.normal_desc.as_deref())
                .map(str::to_owned);
            dir.add_module_entry(
                &id,
                name,
                None,
                summary.as_deref(),
                foldartal,
                &[
                    ("color", "颜色"),
                    ("pos", "位置"),
                    ("rhythm", "文句"),
                    ("usage", "用途"),
                    ("normal_desc", "基础效果"),
                    ("synergy_desc", "协同效果"),
                    ("archive_desc", "档案描述"),
                    ("combine_group_name", "组合组别"),
                ],
            )?;
        }
        if !self.sub_buffs.is_empty() {
            let mut sub = dir.subcategory("sub_buff", "附魔", "Flair")?;
            for mut buff in self.sub_buffs.into_values() {
                let id = buff.id.clone();
                let name = std::mem::take(&mut buff.name);
                let summary = buff.desc.clone().or_else(|| buff.combined_desc.clone());
                sub.add_module_entry(
                    &id,
                    &name,
                    None,
                    summary.as_deref(),
                    buff,
                    &[
                        ("desc", "效果"),
                        ("combined_desc", "组合效果"),
                        ("info", "说明"),
                    ],
                )?;
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Vision {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    vision_datas: BTreeMap<String, Interference>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
struct Interference {
    sight_num: i64,
    level: i64,
    can_foresee: bool,
    status: Option<String>,
    desc1: Option<String>,
    desc2: Option<String>,
}

impl Vision {
    pub(super) fn mount(self, topic: &mut TopicMount<'_>) -> Result<(), String> {
        if self.vision_datas.is_empty() {
            return Ok(());
        }
        let mut dir = topic.category("interference", "抗干扰指数", Some("Anti-Interference"))?;
        for (id, data) in self.vision_datas {
            let name = data
                .status
                .clone()
                .filter(|status| !status.is_empty())
                .unwrap_or_else(|| format!("抗干扰 {}", data.sight_num));
            let summary = data.desc1.clone().or_else(|| data.desc2.clone());
            dir.add_module_entry(
                &id,
                &name,
                None,
                summary.as_deref(),
                data,
                &[
                    ("sight_num", "抗干扰指数"),
                    ("level", "等级"),
                    ("can_foresee", "可预见"),
                    ("desc1", "效果"),
                    ("desc2", "说明"),
                ],
            )?;
        }
        Ok(())
    }
}
