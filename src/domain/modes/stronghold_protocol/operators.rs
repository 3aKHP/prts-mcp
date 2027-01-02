//! Operator shop entries and the reverse index for garrison traits.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::domain::operator::{character_for, resolve_char_id};
use crate::domain::view::DataView;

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
    tmpl_id: Option<String>,
    default_skill_index: Option<i64>,
    default_uni_equip_id: Option<String>,
    golden_chess_id: Option<String>,
    chess_level: Option<i64>,
    chess_type: Option<String>,
    is_hidden: Option<bool>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
struct Status {
    evolve_phase: Option<String>,
    char_level: Option<i64>,
    skill_level: Option<i64>,
    equip_level: Option<i64>,
}
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
pub(super) struct CharChess {
    status: Option<Status>,
    desc: Option<String>,
    equip_slot_num: Option<i64>,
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
    elite: Option<Elite>,
    bond_names: Vec<String>,
    garrison_descriptions: Vec<String>,
    #[serde(skip)]
    operator_name: Option<String>,
}

#[derive(Serialize)]
struct Elite {
    chess_id: String,
    #[serde(flatten)]
    chess: CharChess,
    bond_names: Vec<String>,
    garrison_descriptions: Vec<String>,
}

fn describe(chess: &CharChess, season: &Season) -> (Vec<String>, Vec<String>) {
    let names = chess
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
    let descriptions = chess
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
    (names, descriptions)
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

    for row in season.char_chess_data_dict.values_mut() {
        row.desc = clean_optional(row.desc.take()).filter(|v| v != "error");
    }
    let mut owners = BTreeMap::<String, BTreeSet<String>>::new();
    let mut entries = Vec::new();
    for (id, shop) in std::mem::take(&mut season.char_shop_chess_datas) {
        let char_id = nonempty(shop.char_id.as_deref());
        let operator_name = match char_id {
            Some(id) => {
                if let Some(cached) = operator_names.get(id) {
                    cached.clone()
                } else {
                    let resolved = character_name_checked(view, id)?;
                    operator_names.insert(id.to_owned(), resolved.clone());
                    resolved
                }
            }
            None => None,
        };
        let name = operator_name
            .as_deref()
            .or(char_id)
            .unwrap_or(&id)
            .to_owned();
        let chess = season
            .char_chess_data_dict
            .get(&id)
            .cloned()
            .unwrap_or_default();
        let elite_id = nonempty(shop.golden_chess_id.as_deref())
            .or_else(|| nonempty(chess.upgrade_chess_id.as_deref()));
        let elite = elite_id.and_then(|eid| {
            let row = season.char_chess_data_dict.get(eid)?;
            let (bond_names, garrison_descriptions) = describe(row, season);
            Some(Elite {
                chess_id: eid.to_owned(),
                chess: row.clone(),
                bond_names,
                garrison_descriptions,
            })
        });
        let (bond_names, garrison_descriptions) = describe(&chess, season);
        let op = ("operators", id.as_str());
        for row in std::iter::once(&chess).chain(elite.as_ref().map(|e| &e.chess)) {
            for gid in &row.garrison_ids.0 {
                let g = ("garrisons", gid.as_str());
                let exists = season.garrison_data_dict.contains_key(gid);
                mount.relations.add(op, "garrison", g, "驻防特质", exists);
                if exists {
                    mount.relations.add(g, "chess", op, &name, true);
                    if let Some(cid) = char_id {
                        owners.entry(gid.clone()).or_default().insert(cid.into());
                    }
                }
            }
            for bid in &row.bond_ids.0 {
                let bond = season.bond_info_dict.get_mut(bid);
                if let Some(bond) = bond {
                    bond.members.insert(id.clone(), name.clone());
                } else {
                    mount.relations.add(op, "bond", ("bonds", bid), bid, false);
                }
            }
        }
        for (bid, bond) in &mut season.bond_info_dict {
            if bond.chess_id_list.0.contains(&id)
                || elite
                    .as_ref()
                    .is_some_and(|e| bond.chess_id_list.0.contains(&e.chess_id))
            {
                bond.members.insert(id.clone(), name.clone());
            }
            if bond.members.contains_key(&id) {
                mount.relations.add(
                    op,
                    "bond",
                    ("bonds", bid),
                    &bond.name().unwrap_or_else(|| bid.clone()),
                    true,
                );
            }
        }
        let entry = Operator {
            chess_id: id.clone(),
            shop,
            elite,
            chess,
            bond_names,
            garrison_descriptions,
            operator_name,
        };
        entries.push((id, name, entry));
    }
    if !entries.is_empty() {
        let mut dir = mount.category("operators", "调配干员", "Operators")?;
        for (id, name, entry) in entries {
            let body = search_summary(&entry.body());
            let snippet = body.chars().take(150).collect::<String>();
            dir.add_with_terms(&id, name, snippet, Some(&body), entry)?;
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
                char_ids: owners.remove(&id).unwrap_or_default(),
                id: id.clone(),
                data,
            };
            let names = entry
                .char_ids
                .iter()
                .filter_map(|id| operator_names.get(id)?.as_deref())
                .collect::<Vec<_>>()
                .join("、");
            let text = search_summary(&format!("{} {names}", entry.body()));
            dir.add(&id, name, text, entry)?;
        }
    }
    Ok(())
}

impl CharChess {
    fn append(&self, body: &mut String) {
        if let Some(s) = &self.status {
            append_field(body, "精英阶段", s.evolve_phase.as_deref());
            append_field(body, "干员等级", s.char_level);
            append_field(body, "技能等级", s.skill_level);
            append_field(body, "模组等级", s.equip_level);
        }
        append_field(body, "装备槽", self.equip_slot_num);
    }
}

impl Operator {
    fn body(&self) -> String {
        let mut body = self
            .shop
            .chess_level
            .map_or_else(String::new, |level| format!("等阶 {level}"));
        append_field(&mut body, "干员 ID", nonempty(self.shop.char_id.as_deref()));
        append_field(&mut body, "干员类型", self.shop.chess_type.as_deref());
        append_field(&mut body, "模板 ID", self.shop.tmpl_id.as_deref());
        append_field(&mut body, "默认技能索引", self.shop.default_skill_index);
        self.chess.append(&mut body);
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
        if self.garrison_descriptions.is_empty() {
            append_field(&mut body, "说明", self.chess.desc.as_deref());
        }
        if let Some(e) = &self.elite {
            body.push_str("\n\n## 精锐状态");
            append_field(&mut body, "棋子 ID", Some(&e.chess_id));
            e.chess.append(&mut body);
            append_field(
                &mut body,
                "精锐盟约",
                nonempty(Some(&e.bond_names.join("、"))),
            );
            append_field(
                &mut body,
                "精锐驻防特质",
                nonempty(Some(&e.garrison_descriptions.join("、"))).or(e.chess.desc.as_deref()),
            );
        }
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

fn character_name_checked(view: &DataView, id: &str) -> Result<Option<String>, String> {
    let character = match character_for(view, Some(id)) {
        Ok(character) => character,
        Err(err) if crate::text::cancellation::check().is_err() => return Err(err),
        Err(_) => return Ok(None),
    };
    Ok(character
        .get(id)
        .and_then(|v| v.get("name"))
        .and_then(|v| nonempty(v.as_str()))
        .map(str::to_owned))
}

fn character_name(view: &DataView, id: &str) -> Option<String> {
    let character = character_for(view, Some(id)).ok()?;
    nonempty(character.get(id)?.get("name")?.as_str()).map(str::to_owned)
}

fn operator_link(view: &DataView, id: &str, name: Option<&str>) -> ModeLink {
    let target = name
        .filter(|name| {
            id.starts_with("char_")
                && resolve_char_id(view, name).ok().flatten().as_deref() == Some(id)
        })
        .map(|name| ModeLinkTarget {
            tool: "get_operator_basic_info",
            args: json!({"name": name}),
        });
    ModeLink::direct("operator", id, name, target)
}
