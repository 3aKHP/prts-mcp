//! Season metadata, rules, and equipment.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use super::{
    clean_optional, clean_text, deserialize_null_default, nonempty, Season, SeasonMount, StringList,
};

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
pub(super) struct Bond {
    #[serde(skip_deserializing)]
    bond_id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) chess_id_list: StringList,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    active_param_list: StringList,
    active_condition_template: Option<String>,
    #[serde(skip_deserializing)]
    pub(super) members: BTreeMap<String, String>,
    #[serde(skip_deserializing)]
    phase_counts: Vec<i64>,
    #[serde(skip_deserializing)]
    effect_parameters: BTreeMap<String, f64>,
    #[serde(skip_serializing)]
    name: Option<String>,
    desc: Option<String>,
    active_count: Option<i64>,
    active_condition: Option<String>,
    active_type: Option<String>,
    effect_id: Option<String>,
    weight: Option<i64>,
}

impl Bond {
    pub(super) fn name(&self) -> Option<String> {
        clean_optional(self.name.clone())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
pub(super) struct Trap {
    #[serde(skip_deserializing)]
    chess_id: String,
    char_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    is_golden: bool,
    purchase_price: Option<i64>,
    upgrade_chess_id: Option<String>,
    upgrade_num: Option<i64>,
    trap_duration: Option<i64>,
    effect_id: Option<String>,
    give_bond_id: Option<String>,
    can_give_bond: Option<bool>,
    can_fuse: Option<bool>,
    fuse_with: Option<String>,
    fuse_result: Option<String>,
    item_type: Option<String>,
    #[serde(skip_deserializing)]
    effect_desc: Option<String>,
    #[serde(skip_deserializing)]
    bond_name: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
pub(super) struct Effect {
    #[serde(skip_deserializing)]
    effect_id: String,
    effect_type: Option<String>,
    effect_counter_type: Option<String>,
    continued_round: Option<i64>,
    pub(super) effect_name: Option<String>,
    effect_desc: Option<String>,
    enemy_price: Option<i64>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
pub(super) struct Mode {
    #[serde(skip_deserializing)]
    mode_id: String,
    #[serde(skip_serializing)]
    pub(super) name: Option<String>,
    code: Option<String>,
    pub(super) sort_id: Option<i64>,
    desc: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    effect_desc_list: StringList,
    preposed_mode: Option<String>,
    unlock_text: Option<String>,
    mode_type: Option<String>,
    difficulty: Option<i64>,
    difficulty_desc: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    inactive_bond_id_list: StringList,
    mode_difficulty: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    active_bond_id_list: StringList,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Parameters {
    bond_phase_count_list: Option<serde_json::Value>,
    desc_param_infos: Option<serde_json::Value>,
}

// Some exporters encode empty arrays as objects. Keep only numeric parameters
// explicitly referenced by the description and unambiguous in the buff rows.
impl Parameters {
    fn apply(&self, bond: &mut Bond, buffs: Option<&serde_json::Value>) {
        use serde_json::Value;
        bond.phase_counts = self
            .bond_phase_count_list
            .as_ref()
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_i64)
            .collect();
        let Some(rows) = buffs.and_then(Value::as_array) else {
            return;
        };
        for param in self
            .desc_param_infos
            .as_ref()
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            for field in ["descParamBase", "descParamPerStack"] {
                let Some(key) = param[field].as_str().filter(|v| !v.is_empty()) else {
                    continue;
                };
                let mut found = rows
                    .iter()
                    .filter_map(|v| v["blackboard"].as_array())
                    .flatten()
                    .filter(|v| v["key"] == key);
                let Some(first) = found.next() else { continue };
                if found.next().is_some() || !first["valueStr"].is_null() {
                    continue;
                }
                if let Some(n) = first["value"].as_f64() {
                    bond.effect_parameters.insert(key.into(), n);
                }
            }
        }
    }
}

pub(super) fn prepare(season: &mut Season, links: &mut super::relations::Relations) {
    for (id, row) in &mut season.bond_info_dict {
        if let Some(effect) = row.effect_id.clone().as_ref() {
            if let Some(params) = season.effect_desc_param_data_dict.get(effect) {
                params.apply(row, season.effect_buff_info_data_dict.get(effect));
            }
            links.add(
                ("bonds", id),
                "effect",
                ("effects", effect),
                "盟约效果",
                season.effect_info_data_dict.contains_key(effect),
            );
        }
    }
    for (id, row) in &season.trap_chess_data_dict {
        let src = ("traps", id.as_str());
        for (relation, label, target) in [
            ("upgrade", "进阶装备", &row.upgrade_chess_id),
            ("fuse_with", "合成材料", &row.fuse_with),
            ("fuse_result", "合成产物", &row.fuse_result),
        ] {
            if let Some(t) = target {
                links.add(
                    src,
                    relation,
                    ("traps", t),
                    label,
                    season.trap_chess_data_dict.contains_key(t),
                );
            }
        }
        if let Some(t) = &row.give_bond_id {
            links.add(
                src,
                "bond",
                ("bonds", t),
                "关联的盟约",
                season.bond_info_dict.contains_key(t),
            );
        }
        if let Some(t) = &row.effect_id {
            links.add(
                src,
                "effect",
                ("effects", t),
                "装备效果",
                season.effect_info_data_dict.contains_key(t),
            );
        }
    }
}

pub(super) fn mount(mount: &mut SeasonMount<'_>, season: Season) -> Result<(), String> {
    let effects = season.effect_info_data_dict;
    let bonds = season.bond_info_dict;
    for (bid, bond) in &bonds {
        for (id, name) in &bond.members {
            mount
                .relations
                .add(("bonds", bid), "member", ("operators", id), name, true);
        }
    }

    mount.mount_text(
        ("traps", "装备", "Equipment"),
        season.trap_chess_data_dict,
        |id, row| {
            row.chess_id = id.into();
            let effect = row.effect_id.as_ref().and_then(|id| effects.get(id));
            let mut name = effect
                .and_then(|effect| clean_optional(effect.effect_name.clone()))
                .unwrap_or_else(|| id.into());
            if row.is_golden {
                name.push_str("（进阶）");
            }
            row.effect_desc = effect.and_then(|effect| clean_optional(effect.effect_desc.clone()));
            row.bond_name = row
                .give_bond_id
                .as_ref()
                .and_then(|id| bonds.get(id))
                .and_then(Bond::name);
            let mut body = row.effect_desc.clone().unwrap_or_default();
            append_field(
                &mut body,
                "盟约",
                row.bond_name.as_deref().or(row.give_bond_id.as_deref()),
            );
            append_field(&mut body, "购买价格", row.purchase_price);
            append_field(&mut body, "进阶装备", row.upgrade_chess_id.as_deref());
            append_field(&mut body, "进阶数量", row.upgrade_num);
            append_field(&mut body, "装备时长", row.trap_duration.filter(|n| *n >= 0));
            append_field(&mut body, "可赋予盟约", row.can_give_bond.map(yes_no));
            append_field(&mut body, "可合成", row.can_fuse.map(yes_no));
            append_field(&mut body, "合成材料", row.fuse_with.as_deref());
            append_field(&mut body, "合成产物", row.fuse_result.as_deref());
            (name, body)
        },
    )?;

    mount.mount_text(("bonds", "盟约", "Bonds"), bonds, |id, row| {
        row.bond_id = id.into();
        row.desc = clean_optional(row.desc.take());
        let mut body = row.desc.clone().unwrap_or_default();
        append_field(&mut body, "激活人数", row.active_count);
        append_field(
            &mut body,
            "阶段阈值",
            nonempty(Some(
                &row.phase_counts
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("、"),
            )),
        );
        for (key, n) in &row.effect_parameters {
            append_field(&mut body, key, Some(n));
        }
        append_field(&mut body, "激活条件", row.active_condition.as_deref());
        append_field(&mut body, "激活类型", row.active_type.as_deref());
        append_field(&mut body, "权重", row.weight);
        (row.name().unwrap_or_else(|| id.into()), body)
    })?;

    mount.mount_text(
        ("effects", "效果词条", "Effects"),
        effects,
        |id, row| {
            row.effect_id = id.into();
            row.effect_name = clean_optional(row.effect_name.take());
            row.effect_desc = clean_optional(row.effect_desc.take());
            let mut body = row.effect_desc.clone().unwrap_or_default();
            append_field(&mut body, "效果类型", row.effect_type.as_deref());
            append_field(&mut body, "计数类型", row.effect_counter_type.as_deref());
            append_field(&mut body, "持续回合", row.continued_round);
            append_field(&mut body, "敌人价格", row.enemy_price);
            (row.effect_name.clone().unwrap_or_else(|| id.into()), body)
        },
    )?;

    mount.mount_text(
        ("modes", "子模式", "Modes"),
        season.mode_data_dict,
        |id, row| {
            row.mode_id = id.into();
            row.desc = clean_optional(row.desc.take());
            row.unlock_text = clean_optional(row.unlock_text.take());
            row.effect_desc_list.0 = row
                .effect_desc_list
                .0
                .iter()
                .map(|text| clean_text(text))
                .collect();
            let mut body = row.desc.clone().unwrap_or_default();
            append_field(&mut body, "编号", row.code.as_deref());
            append_field(&mut body, "模式类型", row.mode_type.as_deref());
            append_field(&mut body, "难度", row.mode_difficulty.as_deref());
            append_field(&mut body, "难度等级", row.difficulty);
            row.difficulty_desc = clean_optional(row.difficulty_desc.take());
            append_field(&mut body, "难度说明", row.difficulty_desc.as_deref());
            append_field(
                &mut body,
                "启用盟约",
                nonempty(Some(&row.active_bond_id_list.0.join("、"))),
            );
            append_field(
                &mut body,
                "禁用盟约",
                nonempty(Some(&row.inactive_bond_id_list.0.join("、"))),
            );
            append_field(&mut body, "前置模式", row.preposed_mode.as_deref());
            append_field(&mut body, "解锁条件", row.unlock_text.as_deref());
            append_field(
                &mut body,
                "效果",
                nonempty(Some(&row.effect_desc_list.0.join("\n"))),
            );
            (
                clean_optional(row.name.take()).unwrap_or_else(|| id.into()),
                body,
            )
        },
    )
}

pub(super) fn append_field(body: &mut String, label: &str, value: Option<impl std::fmt::Display>) {
    use std::fmt::Write as _;

    if let Some(value) = value {
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        let _ = write!(body, "{label}：{value}");
    }
}

pub(super) fn yes_no(value: bool) -> &'static str {
    if value {
        "是"
    } else {
        "否"
    }
}
