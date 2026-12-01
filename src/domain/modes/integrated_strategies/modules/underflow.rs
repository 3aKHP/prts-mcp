//! Weather, engine parts and grid zone buoys in 沉沦者的黑流树海.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{deserialize_null_default, item_name, Item, Items, TopicMount, TypeName};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Weathers {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    main_weather_data: BTreeMap<String, Weather>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    sub_weather_data: BTreeMap<String, Weather>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
struct Weather {
    id: String,
    is_positive: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    level: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    level_name: Option<String>,
    #[serde(skip_serializing)]
    name: String,
    #[serde(rename(deserialize = "type"))]
    weather_type: String,
    function_desc: Option<String>,
    desc: Option<String>,
}

impl Weathers {
    pub(super) fn mount(self, topic: &mut TopicMount<'_>) -> Result<(), String> {
        if self.main_weather_data.is_empty() && self.sub_weather_data.is_empty() {
            return Ok(());
        }
        let mut dir = topic.category("weather", "天气", Some("Weather"))?;
        for weather in self.main_weather_data.into_values() {
            weather.mount(&mut dir)?;
        }
        if !self.sub_weather_data.is_empty() {
            let mut dir = dir.subcategory("sub", "副天气", "Sub-Weather")?;
            for weather in self.sub_weather_data.into_values() {
                weather.mount(&mut dir)?;
            }
        }
        Ok(())
    }
}

impl Weather {
    fn mount(mut self, dir: &mut super::CategoryMount<'_>) -> Result<(), String> {
        let id = self.id.clone();
        let name = std::mem::take(&mut self.name);
        let context = self.level_name.clone();
        let summary = self.function_desc.clone().or_else(|| self.desc.clone());
        dir.add_module_entry(
            &id,
            &name,
            context.as_deref(),
            summary.as_deref(),
            self,
            &[
                ("level", "等级"),
                ("is_positive", "正面"),
                ("function_desc", "效果"),
                ("desc", "描述"),
            ],
        )
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Scraps {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    move_scrap_data: BTreeMap<String, MoveScrap>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    goods_scrap_data: BTreeMap<String, Scrap>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    passive_scrap_data: BTreeMap<String, Scrap>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    scrap_type_data: BTreeMap<String, TypeName>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Scrap {
    scrap_id: String,
    sell_price: i64,
    scrap_desc: Option<String>,
}

#[derive(Deserialize)]
struct MoveScrap {
    #[serde(flatten)]
    scrap: Scrap,
    #[serde(flatten)]
    movement: Movement,
}

#[derive(Default, Deserialize, Serialize)]
struct Movement {
    #[serde(skip_serializing_if = "Option::is_none")]
    count: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    range: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    step: Option<i64>,
}

#[derive(Serialize)]
struct ScrapEntry {
    id: String,
    scrap_type: &'static str,
    scrap_type_name: Option<String>,
    sell_price: i64,
    scrap_desc: Option<String>,
    description: Option<String>,
    #[serde(flatten)]
    movement: Movement,
}

impl Scraps {
    pub(super) fn mount(self, topic: &mut TopicMount<'_>, items: &Items) -> Result<(), String> {
        if self.move_scrap_data.is_empty()
            && self.goods_scrap_data.is_empty()
            && self.passive_scrap_data.is_empty()
        {
            return Ok(());
        }
        let mut dir = topic.category("scrap", "引擎配件", Some("Scrap / Engine Part"))?;
        let entries = self
            .move_scrap_data
            .into_values()
            .map(|row| ("MOVE", row.scrap, row.movement))
            .chain(
                self.goods_scrap_data
                    .into_values()
                    .map(|scrap| ("GOODS", scrap, Movement::default())),
            )
            .chain(
                self.passive_scrap_data
                    .into_values()
                    .map(|scrap| ("PASSIVE", scrap, Movement::default())),
            );
        for (scrap_type, scrap, movement) in entries {
            let id = scrap.scrap_id.clone();
            let item = items.get(&id);
            let name = item_name(item, &id);
            let kind = self.scrap_type_data.get(scrap_type);
            let context = kind.map(|kind| kind.type_name.as_str());
            let summary = scrap.scrap_desc.clone();
            dir.add_module_entry(
                &id,
                name,
                context,
                summary.as_deref().or_else(|| item.and_then(Item::summary)),
                ScrapEntry {
                    id: scrap.scrap_id,
                    scrap_type,
                    scrap_type_name: context.map(str::to_owned),
                    sell_price: scrap.sell_price,
                    scrap_desc: scrap.scrap_desc,
                    description: item.and_then(|item| item.description.clone()),
                    movement,
                },
                &[
                    ("scrap_desc", "效果"),
                    ("description", "描述"),
                    ("sell_price", "售价"),
                    ("count", "次数"),
                    ("range", "范围"),
                    ("step", "步数"),
                ],
            )?;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GridZone {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    buoy_item_datas: BTreeMap<String, Buoy>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
struct Buoy {
    #[serde(rename(deserialize = "itemId"))]
    id: String,
    is_visible: bool,
    #[serde(skip_deserializing)]
    usage: Option<String>,
    #[serde(skip_deserializing)]
    description: Option<String>,
}

impl GridZone {
    pub(super) fn mount(self, topic: &mut TopicMount<'_>, items: &Items) -> Result<(), String> {
        if self.buoy_item_datas.is_empty() {
            return Ok(());
        }
        let mut dir = topic.category("grid_zone", "区域浮标", Some("Grid Zone Buoy"))?;
        for mut buoy in self.buoy_item_datas.into_values() {
            let id = buoy.id.clone();
            let item = items.get(&id);
            let name = item_name(item, &id);
            if let Some(item) = item {
                buoy.usage.clone_from(&item.usage);
                buoy.description.clone_from(&item.description);
            }
            dir.add_module_entry(
                &id,
                name,
                None,
                item.and_then(Item::summary),
                buoy,
                &[
                    ("usage", "用途"),
                    ("description", "描述"),
                    ("is_visible", "可见"),
                ],
            )?;
        }
        Ok(())
    }
}
