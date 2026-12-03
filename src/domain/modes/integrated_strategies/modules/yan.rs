//! Archive-backed Coins, Wrath and Sky Nodes in Sui's Garden of Grotesqueries.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::super::ListOrEmptyObj;
use super::{
    deserialize_null_default, item_name, CategoryMount, Item, Items, TopicMount, TypeName,
};

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in super::super) struct CopperArchive {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    coppers: BTreeMap<String, ArchivedCopper>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    copper_types: BTreeMap<String, TypeName>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    lucky_levels: BTreeMap<String, CoinTier>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArchivedCopper {
    id: String,
    display_copper_id: Option<String>,
    archive_type: String,
    copper_type: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    coppers_in_group: ListOrEmptyObj<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Copper {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    copper_data: BTreeMap<String, CopperVariant>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    copper_gild_type_data: BTreeMap<String, Gild>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CopperVariant {
    lucky_level: Option<String>,
    layer_cnt_desc: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    poem_list: ListOrEmptyObj<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
struct Gild {
    gild_type_id: String,
    #[serde(skip_serializing)]
    gild_name: String,
    gild_desc: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
struct CoinTier {
    lucky_level: String,
    #[serde(skip_serializing)]
    lucky_name: String,
    lucky_desc: Option<String>,
    lucky_usage: Option<String>,
}

#[derive(Serialize)]
struct Coin {
    id: String,
    display_copper_id: Option<String>,
    copper_type: String,
    copper_type_name: Option<String>,
    lucky_level: Option<String>,
    lucky_level_name: Option<String>,
    poem_list: Vec<String>,
    layer_cnt_desc: Option<String>,
    variant_count: usize,
    usage: Option<String>,
    description: Option<String>,
}

impl Copper {
    pub(super) fn mount(
        self,
        topic: &mut TopicMount<'_>,
        items: &Items,
        archive: CopperArchive,
    ) -> Result<(), String> {
        // Gilds and coin tiers have their own directories and data sources.
        let coins = archive
            .coppers
            .into_values()
            .filter(|coin| coin.archive_type == "COPPER");
        let mut coins = coins.peekable();
        if coins.peek().is_none()
            && self.copper_gild_type_data.is_empty()
            && archive.lucky_levels.is_empty()
        {
            return Ok(());
        }
        let mut dir = topic.category("coin", "通宝", Some("Coin"))?;
        for coin in coins {
            let id = coin.id.clone();
            let item = coin.display_copper_id.as_ref().and_then(|id| items.get(id));
            let variant = coin
                .display_copper_id
                .as_ref()
                .and_then(|id| self.copper_data.get(id));
            let lucky_level = variant.and_then(|variant| variant.lucky_level.as_deref());
            let tier = lucky_level.and_then(|level| archive.lucky_levels.get(level));
            let copper_type = archive.copper_types.get(&coin.copper_type);
            let context = copper_type.map(|kind| kind.type_name.as_str());
            let name = item_name(item, coin.display_copper_id.as_deref().unwrap_or(&id)).to_owned();
            let entry = Coin {
                id: coin.id,
                display_copper_id: coin.display_copper_id,
                copper_type: coin.copper_type,
                copper_type_name: context.map(str::to_owned),
                lucky_level: lucky_level.map(str::to_owned),
                lucky_level_name: tier.map(|tier| tier.lucky_name.clone()),
                poem_list: variant
                    .map_or_else(Vec::new, |variant| variant.poem_list.as_slice().to_vec()),
                layer_cnt_desc: variant.and_then(|variant| variant.layer_cnt_desc.clone()),
                variant_count: coin.coppers_in_group.as_slice().len(),
                usage: item.and_then(|item| item.usage.clone()),
                description: item.and_then(|item| item.description.clone()),
            };
            dir.add_module_entry(
                &id,
                &name,
                context,
                item.and_then(Item::summary),
                entry,
                &[
                    ("lucky_level_name", "币制"),
                    ("usage", "用途"),
                    ("description", "描述"),
                    ("poem_list", "诗文"),
                    ("layer_cnt_desc", "计数说明"),
                    ("variant_count", "变体数"),
                ],
            )?;
        }
        mount_gilds(&mut dir, self.copper_gild_type_data)?;
        mount_coin_tiers(&mut dir, archive.lucky_levels)
    }
}

fn mount_gilds(dir: &mut CategoryMount<'_>, gilds: BTreeMap<String, Gild>) -> Result<(), String> {
    if gilds.is_empty() {
        return Ok(());
    }
    let mut dir = dir.subcategory("gild", "成色", "Gild")?;
    for mut gild in gilds.into_values() {
        let id = gild.gild_type_id.clone();
        let name = std::mem::take(&mut gild.gild_name);
        let summary = gild.gild_desc.clone();
        dir.add_module_entry(
            &id,
            &name,
            None,
            summary.as_deref(),
            gild,
            &[("gild_desc", "效果")],
        )?;
    }
    Ok(())
}

fn mount_coin_tiers(
    dir: &mut CategoryMount<'_>,
    tiers: BTreeMap<String, CoinTier>,
) -> Result<(), String> {
    if tiers.is_empty() {
        return Ok(());
    }
    let mut dir = dir.subcategory("luck", "币制", "Coin Tier")?;
    for mut tier in tiers.into_values() {
        let id = tier.lucky_level.clone();
        let name = std::mem::take(&mut tier.lucky_name);
        let summary = tier.lucky_usage.clone().or_else(|| tier.lucky_desc.clone());
        dir.add_module_entry(
            &id,
            &name,
            None,
            summary.as_deref(),
            tier,
            &[("lucky_usage", "用途"), ("lucky_desc", "描述")],
        )?;
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Wraths {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    wrath_data: BTreeMap<String, Wrath>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
struct Wrath {
    id: String,
    group: String,
    level: i64,
    level_name: String,
    is_pacified: bool,
    #[serde(skip_serializing)]
    name: String,
    function_desc: Option<String>,
    desc: Option<String>,
}

impl Wraths {
    pub(super) fn mount(self, topic: &mut TopicMount<'_>) -> Result<(), String> {
        if self.wrath_data.is_empty() {
            return Ok(());
        }
        let mut dir = topic.category("wrath", "岁时", Some("Wrath"))?;
        for mut wrath in self.wrath_data.into_values() {
            let id = wrath.id.clone();
            let name = std::mem::take(&mut wrath.name);
            let context = wrath.level_name.clone();
            let summary = wrath.function_desc.clone().or_else(|| wrath.desc.clone());
            dir.add_module_entry(
                &id,
                &name,
                Some(&context),
                summary.as_deref(),
                wrath,
                &[
                    ("level", "等级"),
                    ("function_desc", "效果"),
                    ("desc", "描述"),
                    ("is_pacified", "已平息"),
                ],
            )?;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Sky {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    node_data: BTreeMap<String, SkyNode>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
struct SkyNode {
    evt_type: String,
    #[serde(skip_serializing)]
    name: String,
    desc: Option<String>,
    is_repeatedly: bool,
}

impl Sky {
    pub(super) fn mount(self, topic: &mut TopicMount<'_>) -> Result<(), String> {
        if self.node_data.is_empty() {
            return Ok(());
        }
        let mut dir = topic.category("sky_node", "洞天节点", Some("Sky Node"))?;
        for mut node in self.node_data.into_values() {
            let id = node.evt_type.to_ascii_lowercase();
            let name = std::mem::take(&mut node.name);
            let summary = node.desc.clone();
            dir.add_module_entry(
                &id,
                &name,
                None,
                summary.as_deref(),
                node,
                &[("desc", "描述"), ("is_repeatedly", "可重复")],
            )?;
        }
        Ok(())
    }
}
