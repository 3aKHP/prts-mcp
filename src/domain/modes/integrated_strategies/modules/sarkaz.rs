//! Thoughts, Epochs and node upgrades in Sarkaz's Furnaceside Fables.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{deserialize_null_default, item_name, Item, Items, TopicMount, TypeName};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Fragments {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    fragment_data: BTreeMap<String, Thought>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    fragment_type_data: BTreeMap<String, TypeName>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
struct Thought {
    id: String,
    #[serde(rename(deserialize = "type"))]
    fragment_type: String,
    value: i64,
    weight: i64,
    #[serde(skip_deserializing)]
    fragment_type_name: Option<String>,
    #[serde(skip_deserializing)]
    usage: Option<String>,
    #[serde(skip_deserializing)]
    description: Option<String>,
    #[serde(skip_deserializing)]
    unlock_cond_desc: Option<String>,
}

impl Fragments {
    pub(super) fn mount(self, topic: &mut TopicMount<'_>, items: &Items) -> Result<(), String> {
        if self.fragment_data.is_empty() {
            return Ok(());
        }
        let mut dir = topic.category("thought", "思绪", Some("Thought"))?;
        for mut thought in self.fragment_data.into_values() {
            let id = thought.id.clone();
            let item = items.get(&id);
            let name = item_name(item, &id);
            let kind = self.fragment_type_data.get(&thought.fragment_type);
            thought.fragment_type_name = kind.map(|kind| kind.type_name.clone());
            if let Some(item) = item {
                thought.usage.clone_from(&item.usage);
                thought.description.clone_from(&item.description);
                thought.unlock_cond_desc.clone_from(&item.unlock_cond_desc);
            }
            dir.add_module_entry(
                &id,
                name,
                kind.map(|kind| kind.type_name.as_str()),
                item.and_then(Item::summary),
                thought,
                &[
                    ("value", "价值"),
                    ("weight", "负荷"),
                    ("usage", "用途"),
                    ("description", "描述"),
                    ("unlock_cond_desc", "解锁条件"),
                ],
            )?;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Disasters {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    disaster_data: BTreeMap<String, Epoch>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
struct Epoch {
    id: String,
    #[serde(rename(deserialize = "type"))]
    disaster_type: String,
    level: i64,
    level_name: String,
    #[serde(skip_serializing)]
    name: String,
    function_desc: Option<String>,
    desc: Option<String>,
}

impl Disasters {
    pub(super) fn mount(self, topic: &mut TopicMount<'_>) -> Result<(), String> {
        if self.disaster_data.is_empty() {
            return Ok(());
        }
        let mut dir = topic.category("epoch", "时代", Some("Epoch"))?;
        for mut epoch in self.disaster_data.into_values() {
            let id = epoch.id.clone();
            let name = std::mem::take(&mut epoch.name);
            let level_name = epoch.level_name.clone();
            let summary = epoch.function_desc.clone().or_else(|| epoch.desc.clone());
            dir.add_module_entry(
                &id,
                &name,
                Some(&level_name),
                summary.as_deref(),
                epoch,
                &[
                    ("level", "等级"),
                    ("function_desc", "效果"),
                    ("desc", "描述"),
                ],
            )?;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct NodeUpgrades {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    node_upgrade_data_map: BTreeMap<String, NodeUpgradeGroup>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NodeUpgradeGroup {
    node_type: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    perm_item_list: Vec<NodeUpgrade>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
struct NodeUpgrade {
    upgrade_id: String,
    node_level: i64,
    node_name: String,
    desc: Option<String>,
    cost_item_id: Option<String>,
    cost_item_count: i64,
    #[serde(skip_deserializing)]
    node_type: String,
}

impl NodeUpgrades {
    pub(super) fn mount(self, topic: &mut TopicMount<'_>) -> Result<(), String> {
        if self
            .node_upgrade_data_map
            .values()
            .all(|group| group.perm_item_list.is_empty())
        {
            return Ok(());
        }
        let mut dir = topic.category("node_upgrade", "节点升级", Some("Node Upgrade"))?;
        for group in self.node_upgrade_data_map.into_values() {
            for mut upgrade in group.perm_item_list {
                let id = upgrade.upgrade_id.clone();
                let name = upgrade.node_name.clone();
                let context = format!("Lv.{}", upgrade.node_level);
                let summary = upgrade.desc.clone();
                upgrade.node_type.clone_from(&group.node_type);
                dir.add_module_entry(
                    &id,
                    &name,
                    Some(&context),
                    summary.as_deref(),
                    upgrade,
                    &[
                        ("desc", "效果"),
                        ("cost_item_id", "消耗物品"),
                        ("cost_item_count", "消耗数量"),
                    ],
                )?;
            }
        }
        Ok(())
    }
}
