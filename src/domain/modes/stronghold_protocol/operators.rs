//! Operator shop entries and the reverse index for garrison traits.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::app::DataView;
use crate::domain::operator::{character_for, resolve_char_id};

use super::super::{ModeEntryDetail, ModeLink, ModeLinkTarget, ModeNodeSummary};
use super::categories::{append_field, yes_no, Bond};
use super::{
    clean_optional, deserialize_null_default, nonempty, search_summary, ModeEntry, Season,
    SeasonMount, StringList,
};

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
pub(super) struct ShopChess {
    char_id: Option<String>,
    golden_chess_id: Option<String>,
    chess_level: Option<i64>,
    chess_type: Option<String>,
    is_hidden: Option<bool>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
pub(super) struct CharChess {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    bond_ids: StringList,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    garrison_ids: StringList,
    upgrade_chess_id: Option<String>,
    upgrade_num: Option<i64>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
pub(super) struct Garrison {
    garrison_desc: Option<String>,
    event_type: Option<String>,
    event_type_desc: Option<String>,
    effect_type: Option<String>,
    char_level: Option<i64>,
    description: Option<String>,
}

#[derive(Serialize)]
struct Operator {
    chess_id: String,
    #[serde(flatten)]
    shop: ShopChess,
    #[serde(flatten)]
    chess: CharChess,
    bond_names: Vec<String>,
    garrison_descriptions: Vec<String>,
    #[serde(skip)]
    operator_name: Option<String>,
}

struct GarrisonEntry {
    id: String,
    data: Garrison,
    char_ids: BTreeSet<String>,
}

pub(super) fn mount(
    mount: &mut SeasonMount<'_>,
    season: &mut Season,
    view: &DataView,
    operator_names: &mut BTreeMap<String, Option<String>>,
) -> Result<(), String> {
    for garrison in season.garrison_data_dict.values_mut() {
        garrison.garrison_desc = clean_optional(garrison.garrison_desc.take());
        garrison.description = clean_optional(garrison.description.take());
        garrison.event_type_desc = clean_optional(garrison.event_type_desc.take());
    }

    let mut garrison_operators = garrison_operators(season);
    if !season.char_shop_chess_datas.is_empty() {
        let mut dir = mount.category("operators", "调配干员", "Operators")?;
        for (id, shop) in std::mem::take(&mut season.char_shop_chess_datas) {
            let char_id = nonempty(shop.char_id.as_deref());
            let operator_name = char_id.and_then(|id| {
                operator_names
                    .entry(id.to_owned())
                    .or_insert_with(|| character_name(view, id))
                    .clone()
            });
            let name = operator_name
                .as_deref()
                .or(char_id)
                .unwrap_or(&id)
                .to_owned();

            let chess = season.char_chess_data_dict.remove(&id).unwrap_or_default();
            let bond_names = chess
                .bond_ids
                .0
                .iter()
                .map(|id| {
                    season
                        .bond_info_dict
                        .get(id)
                        .and_then(Bond::name)
                        .unwrap_or_else(|| id.clone())
                })
                .collect();
            let garrison_descriptions = chess
                .garrison_ids
                .0
                .iter()
                .filter_map(|id| {
                    season
                        .garrison_data_dict
                        .get(id)?
                        .description()
                        .map(str::to_owned)
                })
                .collect();

            let entry = Operator {
                chess_id: id.clone(),
                shop,
                chess,
                bond_names,
                garrison_descriptions,
                operator_name,
            };
            let text = search_summary(&entry.body());
            dir.add(&id, name, text, entry)?;
        }
    }

    if !season.garrison_data_dict.is_empty() {
        let mut dir = mount.category("garrisons", "驻防特质", "Garrisons")?;
        for (id, data) in std::mem::take(&mut season.garrison_data_dict) {
            let name = data
                .event_type_desc
                .as_ref()
                .map_or_else(|| id.clone(), |desc| format!("{desc} ({id})"));
            let entry = GarrisonEntry {
                char_ids: garrison_operators.remove(&id).unwrap_or_default(),
                id: id.clone(),
                data,
            };
            let text = search_summary(&entry.body());
            dir.add(&id, name, text, entry)?;
        }
    }
    Ok(())
}

fn garrison_operators(season: &Season) -> BTreeMap<String, BTreeSet<String>> {
    let mut operators = BTreeMap::<String, BTreeSet<String>>::new();
    for (id, shop) in &season.char_shop_chess_datas {
        let Some(char_id) = nonempty(shop.char_id.as_deref()) else {
            continue;
        };
        // Elite chess rows carry traits but usually have no shop row of their own.
        let base = season.char_chess_data_dict.get(id);
        let elite_id =
            nonempty(shop.golden_chess_id.as_deref()).or_else(|| base?.upgrade_chess_id.as_deref());
        let elite = elite_id.and_then(|id| season.char_chess_data_dict.get(id));
        for garrison_id in base
            .into_iter()
            .chain(elite)
            .flat_map(|row| &row.garrison_ids.0)
        {
            operators
                .entry(garrison_id.clone())
                .or_default()
                .insert(char_id.into());
        }
    }
    operators
}

impl Operator {
    fn body(&self) -> String {
        let mut body = self
            .shop
            .chess_level
            .map_or_else(String::new, |level| format!("等阶 {level}"));
        append_field(&mut body, "干员 ID", nonempty(self.shop.char_id.as_deref()));
        append_field(&mut body, "干员类型", self.shop.chess_type.as_deref());
        append_field(
            &mut body,
            "盟约",
            nonempty(Some(&self.bond_names.join("、"))),
        );
        append_field(
            &mut body,
            "驻防特质",
            nonempty(Some(&self.garrison_descriptions.join("\n"))),
        );
        append_field(
            &mut body,
            "精锐棋子",
            nonempty(self.shop.golden_chess_id.as_deref()),
        );
        append_field(
            &mut body,
            "升级棋子",
            self.chess.upgrade_chess_id.as_deref(),
        );
        append_field(&mut body, "升级数量", self.chess.upgrade_num);
        append_field(&mut body, "隐藏", self.shop.is_hidden.map(yes_no));
        body
    }
}

impl ModeEntry for Operator {
    fn detail(&self, view: &DataView, summary: &ModeNodeSummary) -> ModeEntryDetail {
        let links = nonempty(self.shop.char_id.as_deref())
            .map(|id| operator_link(view, id, self.operator_name.as_deref()))
            .into_iter()
            .collect();
        ModeEntryDetail {
            summary: summary.clone(),
            fields: json!(self),
            body: self.body(),
            links,
        }
    }
}

impl Garrison {
    fn description(&self) -> Option<&str> {
        self.garrison_desc
            .as_deref()
            .or(self.description.as_deref())
    }
}

impl GarrisonEntry {
    fn body(&self) -> String {
        let mut body = self.data.description().unwrap_or_default().to_owned();
        if self.data.garrison_desc.is_some() && self.data.description != self.data.garrison_desc {
            append_field(&mut body, "说明", self.data.description.as_deref());
        }
        append_field(&mut body, "触发时机", self.data.event_type_desc.as_deref());
        append_field(&mut body, "效果类型", self.data.effect_type.as_deref());
        append_field(&mut body, "干员等级", self.data.char_level);
        body
    }
}

impl ModeEntry for GarrisonEntry {
    fn detail(&self, view: &DataView, summary: &ModeNodeSummary) -> ModeEntryDetail {
        #[derive(Serialize)]
        struct Fields<'a> {
            garrison_id: &'a str,
            #[serde(flatten)]
            data: &'a Garrison,
            char_ids: &'a BTreeSet<String>,
        }
        let links = self
            .char_ids
            .iter()
            .map(|id| {
                let name = character_name(view, id);
                operator_link(view, id, name.as_deref())
            })
            .collect();
        ModeEntryDetail {
            summary: summary.clone(),
            fields: json!(Fields {
                garrison_id: &self.id,
                data: &self.data,
                char_ids: &self.char_ids
            }),
            body: self.body(),
            links,
        }
    }
}

fn character_name(view: &DataView, id: &str) -> Option<String> {
    let character = character_for(view, Some(id)).ok()?;
    nonempty(character.get(id)?.get("name")?.as_str()).map(str::to_owned)
}

fn operator_link(view: &DataView, id: &str, name: Option<&str>) -> ModeLink {
    let target = name
        .filter(|name| {
            id.starts_with("char_") && matches!(resolve_char_id(view, name), Ok(Some(_)))
        })
        .map(|name| ModeLinkTarget {
            tool: "get_operator_basic_info",
            args: json!({"name": name}),
        });
    ModeLink::direct("operator", id, name, target)
}
