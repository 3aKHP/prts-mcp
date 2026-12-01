//! Integrated Strategies topic, relic and ending projection.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::app::DataView;
use crate::domain::story::reader::story_zip_path;
use crate::storage::{JsonStore, ZipStore};
use crate::text::sanitizer::strip_html_tags;

use super::tree::{ModeDirectory, ModeEntry, ModeTree};
use super::{
    deserialize_null_default, read_mode_table, ModeEntryDetail, ModeLink, ModeLinkTarget,
    ModeNodeSummary, ModeProvider, ModeSearchRecord, MountedMode,
};

const SOURCE: &str = "roguelike_topic_table.json";

pub(super) struct IntegratedStrategies;

impl ModeProvider for IntegratedStrategies {
    fn mount_id(&self) -> &'static str {
        "integrated_strategies"
    }

    fn display_name(&self) -> &'static str {
        "集成战略"
    }

    fn load(&self, view: &DataView) -> Result<Option<Arc<dyn MountedMode>>, String> {
        let Some(RoguelikeTable {
            topics,
            mut details,
        }) = read_mode_table(view, SOURCE)?
        else {
            return Ok(None);
        };
        let mut tree = ModeTree::new(self.mount_id(), self.display_name());
        for (id, topic) in topics {
            let details = details
                .remove(&id)
                .ok_or_else(|| format!("玩法数据 {SOURCE} 缺少集成战略主题 {id} 的详情。"))?;
            let dir = tree.root.add_dir(
                &id,
                &topic.name,
                topic.module_types.map(ModuleTypes::subtitle),
            )?;
            let context = TopicContext {
                name: &topic.name,
                aliases: aliases(&id),
            };
            add_relics(
                dir,
                &context,
                details.items,
                details.difficulty_upgrade_relic_groups,
                &mut tree.records,
            )?;
            add_endings(
                dir,
                &context,
                details.endings,
                details.archive_comp,
                &mut tree.records,
            )?;
        }
        tree.records.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        Ok(Some(Arc::new(tree)))
    }
}

#[derive(Deserialize)]
struct RoguelikeTable {
    topics: BTreeMap<String, Topic>,
    details: BTreeMap<String, TopicDetails>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Topic {
    name: String,
    module_types: Option<ModuleTypes>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TopicDetails {
    items: BTreeMap<String, Relic>,
    endings: BTreeMap<String, Ending>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    difficulty_upgrade_relic_groups: BTreeMap<String, RelicGroup>,
    archive_comp: Option<Archive>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ModuleTypes {
    List(Vec<String>),
    Empty(EmptyObject),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyObject {}

impl ModuleTypes {
    fn subtitle(self) -> String {
        match self {
            Self::List(types) if !types.is_empty() => format!("模块：{}", types.join("、")),
            _ => "模块：无".into(),
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
struct Relic {
    id: String,
    #[serde(skip_serializing)]
    name: String,
    #[serde(rename = "type", skip_serializing)]
    item_type: String,
    #[serde(default)]
    rarity: Option<String>,
    #[serde(default)]
    sub_type: Option<String>,
    usage: Option<String>,
    description: Option<String>,
    unlock_cond_desc: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RelicGroup {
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

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
struct Ending {
    id: String,
    #[serde(skip_serializing)]
    name: String,
    desc: Option<String>,
    change_ending_desc: Option<String>,
    boss_icon_id: Option<String>,
}

#[derive(Deserialize)]
struct Archive {
    endbook: Option<EndbookCollection>,
}

#[derive(Deserialize)]
struct EndbookCollection {
    endbook: BTreeMap<String, Endbook>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
struct Endbook {
    end_id: String,
    #[serde(skip_serializing)]
    ending_id: String,
    title: String,
    has_avg: bool,
    avg_id: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_null_default",
        rename(deserialize = "clientEndbookItemDatas")
    )]
    endbook_items: Vec<EndbookItem>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
struct EndbookItem {
    #[serde(rename(deserialize = "endBookId"))]
    id: String,
    #[serde(rename(deserialize = "endbookName"))]
    name: String,
    unlock_desc: Option<String>,
    text_id: Option<String>,
}

enum IsEntry {
    Relic(Relic, Option<Arc<[RelicVariant]>>),
    Ending(Ending, Option<Endbook>),
}

struct TopicContext<'a> {
    name: &'a str,
    aliases: &'static str,
}

impl TopicContext<'_> {
    fn record(
        &self,
        path: String,
        category: &'static str,
        label: &str,
        name: &str,
        id: &str,
        summary: Option<&str>,
    ) -> ModeSearchRecord {
        let topic = self.name;
        let aliases = self.aliases;
        let text = strip_html_tags(summary.unwrap_or_default());
        let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        ModeSearchRecord {
            path,
            name: name.into(),
            topic: topic.into(),
            category,
            search_text: format!(
                "{topic} {aliases} {label} {name} {id} {one_line} {topic} {aliases}"
            ),
            text,
        }
    }
}

fn aliases(id: &str) -> &'static str {
    match id {
        "rogue_1" => "傀影 IS1 IS#1 猩红孤钻",
        "rogue_2" => "水月 IS2 IS#2 深蓝之树",
        "rogue_3" => "萨米 IS3 IS#3 银凇止境",
        "rogue_4" => "萨卡兹 IS4 IS#4 无终奇语",
        "rogue_5" => "界园 岁 IS5 IS#5 界园志异",
        "rogue_6" => "树海 黑流 IS6 IS#6 黑流树海",
        _ => "",
    }
}

fn add_relics(
    topic: &mut ModeDirectory<IsEntry>,
    context: &TopicContext<'_>,
    items: BTreeMap<String, Relic>,
    groups: BTreeMap<String, RelicGroup>,
    records: &mut Vec<ModeSearchRecord>,
) -> Result<(), String> {
    let dir = topic.add_dir("relic", "藏品", None)?;
    let mut relics = BTreeMap::new();
    for relic in items.into_values().filter(|item| item.item_type == "RELIC") {
        let id = relic.id.clone();
        if relics.insert(id.clone(), relic).is_some() {
            return Err(format!(
                "集成战略主题 {} 有重复藏品 ID：{id}。",
                context.name
            ));
        }
    }

    let mut variants = variant_index(dir, &relics, groups)?;
    for (id, relic) in relics {
        records.push(context.record(
            dir.child_path(&id),
            "relic",
            "藏品",
            &relic.name,
            &id,
            relic.usage.as_deref(),
        ));
        dir.add_entry(
            &id,
            relic.name.clone(),
            context.name.into(),
            IsEntry::Relic(relic, variants.remove(&id)),
        )?;
    }
    Ok(())
}

fn variant_index(
    dir: &ModeDirectory<IsEntry>,
    relics: &BTreeMap<String, Relic>,
    groups: BTreeMap<String, RelicGroup>,
) -> Result<HashMap<String, Arc<[RelicVariant]>>, String> {
    let mut index = HashMap::new();
    for (group_id, group) in groups {
        let mut variants = Vec::new();
        for grade in group.relic_data {
            let id = grade.relic_id;
            let relic = relics.get(&id).ok_or_else(|| {
                format!(
                    "强化变体组 {group_id} 引用了不存在的藏品 `{}`。",
                    dir.child_path(&id)
                )
            })?;
            variants.push(RelicVariant {
                path: dir.child_path(&id),
                id,
                name: relic.name.clone(),
                equivalent_grade: grade.equivalent_grade,
                usage: relic.usage.clone(),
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

fn add_endings(
    topic: &mut ModeDirectory<IsEntry>,
    context: &TopicContext<'_>,
    endings: BTreeMap<String, Ending>,
    archive: Option<Archive>,
    records: &mut Vec<ModeSearchRecord>,
) -> Result<(), String> {
    let dir = topic.add_dir("ending", "结局", None)?;
    let mut endbooks = HashMap::new();
    if let Some(collection) = archive.and_then(|archive| archive.endbook) {
        for endbook in collection.endbook.into_values() {
            let ending_id = endbook.ending_id.clone();
            if endbooks.insert(ending_id.clone(), endbook).is_some() {
                return Err(format!(
                    "集成战略主题 {} 有重复结局手记：{ending_id}。",
                    context.name
                ));
            }
        }
    }
    for ending in endings.into_values() {
        let id = ending.id.clone();
        records.push(context.record(
            dir.child_path(&id),
            "ending",
            "结局",
            &ending.name,
            &id,
            ending.desc.as_deref(),
        ));
        dir.add_entry(
            &id,
            ending.name.clone(),
            context.name.into(),
            IsEntry::Ending(ending, endbooks.remove(&id)),
        )?;
    }
    Ok(())
}

impl ModeEntry for IsEntry {
    fn detail(&self, view: &DataView, summary: &ModeNodeSummary) -> ModeEntryDetail {
        match self {
            Self::Relic(relic, variants) => relic_detail(summary, relic, variants.as_deref()),
            Self::Ending(ending, endbook) => ending_detail(view, summary, ending, endbook.as_ref()),
        }
    }
}

fn relic_detail(
    summary: &ModeNodeSummary,
    relic: &Relic,
    variants: Option<&[RelicVariant]>,
) -> ModeEntryDetail {
    let mut fields = json!(relic);
    let mut body = String::new();
    append_text(&mut body, "稀有度", relic.rarity.as_deref());
    append_text(&mut body, "子类型", relic.sub_type.as_deref());
    append_text(&mut body, "效果", relic.usage.as_deref());
    append_text(&mut body, "描述", relic.description.as_deref());
    append_text(&mut body, "解锁条件", relic.unlock_cond_desc.as_deref());
    if let Some(variants) = variants {
        fields["variants"] = json!(variants);
        append_heading(&mut body, "强化变体");
        for variant in variants {
            let _ = write!(
                body,
                "\n- 等效难度 {} · {} · `{}`",
                variant.equivalent_grade, variant.name, variant.path
            );
            if let Some(usage) = variant.usage.as_deref().filter(|usage| !usage.is_empty()) {
                let _ = write!(body, " · {}", strip_html_tags(usage));
            }
        }
    }
    ModeEntryDetail {
        summary: summary.clone(),
        fields,
        body,
        links: Vec::new(),
    }
}

fn ending_detail(
    view: &DataView,
    summary: &ModeNodeSummary,
    ending: &Ending,
    endbook: Option<&Endbook>,
) -> ModeEntryDetail {
    let mut fields = json!(ending);
    let mut body = String::new();
    let mut links = Vec::new();
    append_text(&mut body, "结局描述", ending.desc.as_deref());
    append_text(&mut body, "结局变化", ending.change_ending_desc.as_deref());
    append_text(&mut body, "首领图标", ending.boss_icon_id.as_deref());
    if let Some(endbook) = endbook {
        fields["endbook"] = json!(endbook);
        let store = view.story_store();
        if let Some(id) = endbook
            .avg_id
            .as_deref()
            .filter(|id| endbook.has_avg && !id.is_empty())
        {
            links.push(story_link(
                store.as_ref(),
                "ending_story",
                id,
                Some("结局剧情"),
            ));
        }
        append_heading(&mut body, &format!("结局手记 · {}", endbook.title));
        for item in &endbook.endbook_items {
            let _ = write!(body, "\n- {}", item.name);
            if let Some(desc) = item.unlock_desc.as_deref().filter(|desc| !desc.is_empty()) {
                let _ = write!(body, " · {}", strip_html_tags(desc));
            }
            if let Some(id) = item.text_id.as_deref().filter(|id| !id.is_empty()) {
                links.push(story_link(
                    store.as_ref(),
                    "endbook_note",
                    id,
                    Some(&item.name),
                ));
            }
        }
    }
    ModeEntryDetail {
        summary: summary.clone(),
        fields,
        body,
        links,
    }
}

fn append_heading(body: &mut String, title: &str) {
    if !body.is_empty() {
        body.push_str("\n\n");
    }
    let _ = write!(body, "## {title}");
}

fn append_text(body: &mut String, label: &str, text: Option<&str>) {
    if let Some(text) = text.filter(|text| !text.is_empty()) {
        if !body.is_empty() {
            body.push('\n');
        }
        let _ = write!(body, "- {label}：{}", strip_html_tags(text));
    }
}

fn story_link(
    store: Option<&ZipStore>,
    relation: &'static str,
    id: &str,
    label: Option<&str>,
) -> ModeLink {
    let target = store
        .is_some_and(|store| matches!(store.exists(&story_zip_path(id)), Ok(true)))
        .then(|| ModeLinkTarget {
            tool: "read_story",
            args: json!({"story_key": id}),
        });
    ModeLink::direct(relation, id, label, target)
}
