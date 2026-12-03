//! Item-backed categories and the upgrade groups for relics and tactical squads.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{
    append_heading, append_text, deserialize_null_default, strip_html_tags, CategoryMount,
    ModeEntryDetail, ModeNodeSummary, RoguelikeEntry, TopicMount,
};

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
pub(super) struct Item {
    id: String,
    #[serde(skip_serializing)]
    pub(super) name: String,
    #[serde(rename = "type", skip_serializing)]
    kind: ItemKind,
    rarity: Option<String>,
    sub_type: Option<String>,
    pub(super) usage: Option<String>,
    pub(super) description: Option<String>,
    pub(super) unlock_cond_desc: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum ItemKind {
    Relic,
    Band,
    ActiveTool,
    ExploreTool,
    Capsule,
    #[serde(other)]
    Other,
}

#[derive(Default, Deserialize)]
pub(super) struct RelicArchive {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    relic: BTreeMap<String, ArchivedRelic>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArchivedRelic {
    relic_id: Option<String>,
    order_id: Option<String>,
    is_sp_relic: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RelicGroup {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    relic_data: Vec<RelicGrade>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RelicGrade {
    relic_id: String,
    equivalent_grade: i64,
}

#[derive(Serialize)]
struct RelicVariant {
    id: String,
    name: String,
    equivalent_grade: i64,
    usage: Option<String>,
    path: String,
}

pub(super) struct Relic {
    item: Item,
    archive: Option<ArchivedRelic>,
    variants: Option<Arc<[RelicVariant]>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BandRef {
    item_id: String,
    band_level: Option<i64>,
    normal_band_id: Option<String>,
}

#[derive(Serialize)]
struct SquadVariant {
    id: String,
    name: String,
    band_level: Option<i64>,
    usage: Option<String>,
    path: String,
}

pub(super) struct Squad {
    item: Item,
    band_level: Option<i64>,
    variants: Option<Arc<[SquadVariant]>>,
}

pub(super) fn mount(
    topic: &mut TopicMount<'_>,
    items: BTreeMap<String, Item>,
    relic_groups: BTreeMap<String, RelicGroup>,
    relic_archive: RelicArchive,
    band_refs: BTreeMap<String, BandRef>,
) -> Result<(), String> {
    let mut relics = BTreeMap::new();
    let (mut squads, mut support_items, mut explore_tools, mut plays) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for item in items.into_values() {
        match item.kind {
            ItemKind::Relic => {
                let id = item.id.clone();
                if relics.insert(id.clone(), item).is_some() {
                    return Err(format!("集成战略主题 {} 有重复藏品 ID：{id}。", topic.name));
                }
            }
            ItemKind::Band => squads.push(item),
            ItemKind::ActiveTool => support_items.push(item),
            ItemKind::ExploreTool => explore_tools.push(item),
            ItemKind::Capsule => plays.push(item),
            ItemKind::Other => {}
        }
    }

    mount_relics(topic, relics, relic_groups, relic_archive)?;
    mount_squads(topic, squads, band_refs)?;
    for (id, label, english, entries) in [
        (
            "support_item",
            "支援道具",
            Some("Support Item"),
            support_items,
        ),
        ("explore_tool", "探索道具", None, explore_tools),
        ("play", "剧目", Some("Play"), plays),
    ] {
        if !entries.is_empty() {
            let mut dir = topic.category(id, label, english)?;
            for item in entries {
                let id = item.id.clone();
                let name = item.name.clone();
                let summary = item.summary().map(str::to_owned);
                dir.add_entry(&id, &name, summary.as_deref(), RoguelikeEntry::Item(item))?;
            }
        }
    }
    Ok(())
}

fn mount_relics(
    topic: &mut TopicMount<'_>,
    relics: BTreeMap<String, Item>,
    groups: BTreeMap<String, RelicGroup>,
    archive: RelicArchive,
) -> Result<(), String> {
    let mut dir = topic.category("relic", "藏品", None)?;
    let mut archived: HashMap<_, _> = archive
        .relic
        .into_iter()
        .map(|(key, mut relic)| {
            let id = relic
                .relic_id
                .take()
                .filter(|id| !id.is_empty())
                .unwrap_or(key);
            (id, relic)
        })
        .collect();
    let mut variants = relic_variants(&dir, &relics, groups)?;
    for (id, item) in relics {
        let name = item.name.clone();
        let usage = item.usage.clone();
        dir.add_entry(
            &id,
            &name,
            usage.as_deref(),
            RoguelikeEntry::Relic(Relic {
                item,
                archive: archived.remove(&id),
                variants: variants.remove(&id),
            }),
        )?;
    }
    Ok(())
}

fn relic_variants(
    dir: &CategoryMount<'_>,
    relics: &BTreeMap<String, Item>,
    groups: BTreeMap<String, RelicGroup>,
) -> Result<HashMap<String, Arc<[RelicVariant]>>, String> {
    let mut index = HashMap::new();
    for (group_id, group) in groups {
        let mut variants = Vec::new();
        for grade in group.relic_data {
            let id = grade.relic_id;
            let path = dir.dir.child_path(&id);
            let relic = relics
                .get(&id)
                .ok_or_else(|| format!("强化变体组 {group_id} 引用了不存在的藏品 `{path}`。"))?;
            variants.push(RelicVariant {
                id,
                name: relic.name.clone(),
                equivalent_grade: grade.equivalent_grade,
                usage: relic.usage.clone(),
                path,
            });
        }
        variants
            .sort_unstable_by(|a, b| (a.equivalent_grade, &a.id).cmp(&(b.equivalent_grade, &b.id)));
        let variants: Arc<[RelicVariant]> = variants.into();
        for variant in variants.iter() {
            if index
                .insert(variant.id.clone(), Arc::clone(&variants))
                .is_some()
            {
                return Err(format!("藏品 `{}` 属于多个强化变体组。", variant.path));
            }
        }
    }
    Ok(index)
}

fn mount_squads(
    topic: &mut TopicMount<'_>,
    squads: Vec<Item>,
    band_refs: BTreeMap<String, BandRef>,
) -> Result<(), String> {
    if squads.is_empty() {
        return Ok(());
    }

    let mut dir = topic.category("squad", "战术分队", Some("Tactical Squad"))?;
    let refs: HashMap<_, _> = band_refs
        .values()
        .map(|band| (band.item_id.as_str(), band))
        .collect();
    let mut groups: HashMap<&str, Vec<&Item>> = HashMap::new();
    for item in &squads {
        let base = refs
            .get(item.id.as_str())
            .and_then(|band| band.normal_band_id.as_deref())
            .filter(|id| !id.is_empty())
            .unwrap_or(&item.id);
        groups.entry(base).or_default().push(item);
    }
    let mut index = HashMap::new();
    for group in groups.into_values().filter(|group| group.len() > 1) {
        let mut variants: Vec<_> = group
            .into_iter()
            .map(|item| SquadVariant {
                id: item.id.clone(),
                name: item.name.clone(),
                usage: item.usage.clone(),
                band_level: refs.get(item.id.as_str()).and_then(|band| band.band_level),
                path: dir.dir.child_path(&item.id),
            })
            .collect();
        variants.sort_unstable_by(|a, b| (a.band_level, &a.id).cmp(&(b.band_level, &b.id)));
        let variants: Arc<[SquadVariant]> = variants.into();
        for variant in variants.iter() {
            index.insert(variant.id.clone(), Arc::clone(&variants));
        }
    }
    for item in squads {
        let id = item.id.clone();
        let band_level = refs.get(id.as_str()).and_then(|band| band.band_level);
        let name = item.name.clone();
        let level = band_level
            .filter(|level| *level > 0)
            .map(|level| format!("Lv.{level}"));
        let summary = item.summary().map(str::to_owned);
        dir.add_entry_with_context(
            &id,
            &name,
            level.as_deref(),
            summary.as_deref(),
            RoguelikeEntry::Squad(Squad {
                item,
                band_level,
                variants: index.remove(&id),
            }),
        )?;
    }
    Ok(())
}

impl Item {
    pub(super) fn summary(&self) -> Option<&str> {
        self.usage
            .as_deref()
            .filter(|usage| !usage.is_empty())
            .or(self.description.as_deref())
    }

    pub(super) fn detail(&self, summary: &ModeNodeSummary) -> ModeEntryDetail {
        let mut body = String::new();
        append_text(&mut body, "稀有度", self.rarity.as_deref());
        append_text(&mut body, "子类型", self.sub_type.as_deref());
        append_text(&mut body, "效果", self.usage.as_deref());
        append_text(&mut body, "描述", self.description.as_deref());
        append_text(&mut body, "解锁条件", self.unlock_cond_desc.as_deref());
        ModeEntryDetail {
            summary: summary.clone(),
            fields: json!(self),
            body,
            links: Vec::new(),
        }
    }
}

impl Relic {
    pub(super) fn detail(&self, summary: &ModeNodeSummary) -> ModeEntryDetail {
        let mut detail = self.item.detail(summary);
        if let Some(archive) = &self.archive {
            if let Some(id) = &archive.order_id {
                detail.fields["order_id"] = json!(id);
                append_text(&mut detail.body, "藏品编号", Some(id));
            }
            if let Some(special) = archive.is_sp_relic {
                detail.fields["is_sp_relic"] = json!(special);
                append_text(
                    &mut detail.body,
                    "特殊藏品",
                    Some(if special { "是" } else { "否" }),
                );
            }
        }
        if let Some(variants) = &self.variants {
            detail.fields["variants"] = json!(variants.as_ref());
            append_heading(&mut detail.body, "强化变体");
            for variant in variants.iter() {
                let _ = write!(
                    detail.body,
                    "\n- 等效难度 {} · {} · `{}`",
                    variant.equivalent_grade, variant.name, variant.path
                );
                append_usage(&mut detail.body, variant.usage.as_deref());
            }
        }
        detail
    }
}

impl Squad {
    pub(super) fn detail(&self, summary: &ModeNodeSummary) -> ModeEntryDetail {
        let mut detail = self.item.detail(summary);
        detail.fields["band_level"] = json!(self.band_level);
        if let Some(variants) = &self.variants {
            detail.fields["variants"] = json!(variants.as_ref());
            append_heading(&mut detail.body, "强化变体");
            for variant in variants.iter() {
                let _ = write!(detail.body, "\n- {}", variant.name);
                if let Some(level) = variant.band_level {
                    let _ = write!(detail.body, " Lv.{level}");
                }
                let _ = write!(detail.body, " · `{}`", variant.path);
                append_usage(&mut detail.body, variant.usage.as_deref());
            }
        }
        detail
    }
}

fn append_usage(body: &mut String, usage: Option<&str>) {
    if let Some(usage) = usage.filter(|usage| !usage.is_empty()) {
        let _ = write!(body, " · {}", strip_html_tags(usage));
    }
}
