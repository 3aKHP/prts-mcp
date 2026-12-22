//! Light ranges and dice in Mizuki & Caerula Arbor.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::{deserialize_null_default, item_name, Items, TopicMount};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SanCheck {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    san_ranges: Vec<SanRange>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
struct SanRange {
    san_max: i64,
    dice_group_id: Option<String>,
    description: String,
    san_dungeon_effect: Option<String>,
}

impl SanCheck {
    pub(super) fn mount(self, topic: &mut TopicMount<'_>) -> Result<(), String> {
        if self.san_ranges.is_empty() {
            return Ok(());
        }
        let mut dir = topic.category("light", "灯火与排异", Some("Light / Rejection"))?;
        let mut thresholds = BTreeSet::new();
        for (index, range) in self.san_ranges.into_iter().enumerate() {
            let id = if thresholds.insert(range.san_max) {
                format!("san_{}", range.san_max)
            } else {
                format!("range_{index}")
            };
            let name = range
                .description
                .trim_start()
                .strip_prefix('<')
                .and_then(|text| text.split_once('>'))
                .map(|(title, _)| title.trim())
                .filter(|title| {
                    !title.is_empty() && !title.starts_with(['@', '/', '#']) && !title.contains('=')
                })
                .map_or_else(|| format!("灯火 ≤ {}", range.san_max), str::to_owned);
            let summary = range.description.clone();
            dir.add_module_entry(
                &id,
                &name,
                None,
                Some(&summary),
                range,
                &[
                    ("san_max", "灯火上限"),
                    ("description", "描述"),
                    ("dice_group_id", "骰子组"),
                    ("san_dungeon_effect", "排异效果"),
                ],
            )?;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
pub(super) struct Dice {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    dice: BTreeMap<String, Die>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
struct Die {
    #[serde(rename(deserialize = "diceId"))]
    id: String,
    #[serde(rename(deserialize = "diceFaceCount"))]
    face_count: i64,
    description: Option<String>,
    upgrade_dice_id: Option<String>,
    battle_dice_id: Option<String>,
    #[serde(skip_deserializing)]
    usage: Option<String>,
}

impl Dice {
    pub(super) fn mount(self, topic: &mut TopicMount<'_>, items: &Items) -> Result<(), String> {
        if self.dice.is_empty() {
            return Ok(());
        }
        let mut dir = topic.category("dice", "骰子", Some("Die"))?;
        for mut die in self.dice.into_values() {
            let id = die.id.clone();
            let item = items.get(&id);
            let name = item_name(item, &id);
            die.usage = item.and_then(|item| item.usage.clone());
            let summary = die.usage.clone().or_else(|| die.description.clone());
            dir.add_module_entry(
                &id,
                name,
                None,
                summary.as_deref(),
                die,
                &[
                    ("face_count", "面数"),
                    ("usage", "用途"),
                    ("description", "描述"),
                    ("upgrade_dice_id", "升级骰子"),
                    ("battle_dice_id", "战斗骰子"),
                ],
            )?;
        }
        Ok(())
    }
}
