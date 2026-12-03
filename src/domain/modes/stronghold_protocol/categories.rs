//! Season metadata, rules, and equipment.

use serde::{Deserialize, Serialize};

use super::{
    clean_optional, clean_text, deserialize_null_default, nonempty, Season, SeasonMount, StringList,
};

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
pub(super) struct Bond {
    #[serde(skip_deserializing)]
    bond_id: String,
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
pub(super) struct Band {
    #[serde(skip_deserializing)]
    band_id: String,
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
    effect_name: Option<String>,
    effect_desc: Option<String>,
    enemy_price: Option<i64>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
pub(super) struct Boss {
    #[serde(skip_deserializing)]
    boss_id: String,
    sort_id: Option<i64>,
    weight: Option<i64>,
    blood_point: Option<i64>,
    blood_point_normal: Option<i64>,
    blood_point_hard: Option<i64>,
    blood_point_abyss: Option<i64>,
    is_hiding_boss: Option<bool>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
pub(super) struct Mode {
    #[serde(skip_deserializing)]
    mode_id: String,
    #[serde(skip_serializing)]
    pub(super) name: Option<String>,
    code: Option<String>,
    sort_id: Option<i64>,
    desc: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    effect_desc_list: StringList,
    preposed_mode: Option<String>,
    unlock_text: Option<String>,
    mode_type: Option<String>,
    mode_difficulty: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    active_bond_id_list: StringList,
}

pub(super) fn mount(mount: &mut SeasonMount<'_>, season: Season) -> Result<(), String> {
    let effects = season.effect_info_data_dict;
    let bonds = season.bond_info_dict;

    mount.mount_text(
        ("bands", "策略", "Strategies"),
        season.band_data_list_dict,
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
            append_field(&mut body, "装备时长", row.trap_duration);
            (name, body)
        },
    )?;

    mount.mount_text(("bonds", "盟约", "Bonds"), bonds, |id, row| {
        row.bond_id = id.into();
        row.desc = clean_optional(row.desc.take());
        let mut body = row.desc.clone().unwrap_or_default();
        append_field(&mut body, "激活人数", row.active_count);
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
        ("bosses", "首领", "Bosses"),
        season.boss_info_dict,
        |id, row| {
            row.boss_id = id.into();
            let mut body = String::new();
            append_field(&mut body, "权重", row.weight);
            append_field(&mut body, "生命值", row.blood_point);
            append_field(&mut body, "普通生命值", row.blood_point_normal);
            append_field(&mut body, "困难生命值", row.blood_point_hard);
            append_field(&mut body, "深渊生命值", row.blood_point_abyss);
            append_field(&mut body, "隐藏首领", row.is_hiding_boss.map(yes_no));
            (id.into(), body)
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
