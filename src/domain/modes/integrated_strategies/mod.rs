//! Integrated Strategies projections for the shared categories of each theme.

mod difficulty;
mod ending;
mod items;
mod monthly_squad;
mod scene;

use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::Arc;

use serde::Deserialize;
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

use self::difficulty::Difficulty;
use self::ending::{Endbook, EndbookCollection, Ending};
use self::items::{BandRef, Item, Relic, RelicArchive, RelicGroup, Squad};
use self::monthly_squad::{ChatArchive, MonthlySquad, MonthlySquadEntry};
use self::scene::{Choice, Scene, SceneEntry};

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
            let mut mount = TopicMount {
                dir,
                name: &topic.name,
                aliases: aliases(&id),
                records: &mut tree.records,
            };
            details.mount(&mut mount)?;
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
    #[serde(default, deserialize_with = "deserialize_null_default")]
    items: BTreeMap<String, Item>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    endings: BTreeMap<String, Ending>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    difficulty_upgrade_relic_groups: BTreeMap<String, RelicGroup>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    band_ref: BTreeMap<String, BandRef>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    month_squad: BTreeMap<String, MonthlySquad>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    choice_scenes: BTreeMap<String, Scene>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    choices: BTreeMap<String, Choice>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    difficulties: Vec<Difficulty>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    archive_comp: Archive,
}

impl TopicDetails {
    fn mount(self, topic: &mut TopicMount<'_>) -> Result<(), String> {
        items::mount(
            topic,
            self.items,
            self.difficulty_upgrade_relic_groups,
            self.archive_comp.relic,
            self.band_ref,
        )?;
        ending::mount(topic, self.endings, self.archive_comp.endbook)?;
        monthly_squad::mount(topic, self.month_squad, self.archive_comp.chat)?;
        scene::mount(topic, self.choice_scenes, self.choices)?;
        difficulty::mount(topic, self.difficulties)
    }
}

#[derive(Default, Deserialize)]
struct Archive {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    endbook: EndbookCollection,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    relic: RelicArchive,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    chat: ChatArchive,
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

enum RoguelikeEntry {
    Relic(Relic),
    Ending(Ending, Option<Endbook>),
    Squad(Squad),
    MonthlySquad(MonthlySquadEntry),
    Scene(SceneEntry),
    Difficulty(Difficulty),
    Item(Item),
}

impl ModeEntry for RoguelikeEntry {
    fn detail(&self, view: &DataView, summary: &ModeNodeSummary) -> ModeEntryDetail {
        match self {
            Self::Relic(relic) => relic.detail(summary),
            Self::Ending(ending, endbook) => {
                ending::detail(view, summary, ending, endbook.as_ref())
            }
            Self::Squad(squad) => squad.detail(summary),
            Self::MonthlySquad(squad) => squad.detail(view, summary),
            Self::Scene(scene) => scene.detail(summary),
            Self::Difficulty(difficulty) => difficulty.detail(summary),
            Self::Item(item) => item.detail(summary),
        }
    }
}

struct TopicMount<'a> {
    dir: &'a mut ModeDirectory<RoguelikeEntry>,
    name: &'a str,
    aliases: &'static str,
    records: &'a mut Vec<ModeSearchRecord>,
}

impl TopicMount<'_> {
    fn category(
        &mut self,
        id: &'static str,
        label: &'static str,
        subtitle: Option<&str>,
    ) -> Result<CategoryMount<'_>, String> {
        Ok(CategoryMount {
            dir: self.dir.add_dir(id, label, subtitle.map(str::to_owned))?,
            id,
            label,
            topic_name: self.name,
            aliases: self.aliases,
            records: self.records,
        })
    }
}

struct CategoryMount<'a> {
    dir: &'a mut ModeDirectory<RoguelikeEntry>,
    id: &'static str,
    label: &'static str,
    topic_name: &'a str,
    aliases: &'static str,
    records: &'a mut Vec<ModeSearchRecord>,
}

impl CategoryMount<'_> {
    fn add_entry(
        &mut self,
        id: &str,
        name: &str,
        summary: Option<&str>,
        data: RoguelikeEntry,
    ) -> Result<(), String> {
        self.add_entry_with_context(id, name, None, summary, data)
    }

    fn add_entry_with_context(
        &mut self,
        id: &str,
        name: &str,
        context: Option<&str>,
        summary: Option<&str>,
        data: RoguelikeEntry,
    ) -> Result<(), String> {
        let topic = self.topic_name;
        let aliases = self.aliases;
        let label = self.label;
        let text = strip_html_tags(summary.unwrap_or_default());
        let (subtitle, text) = match context {
            Some(context) if text.trim().is_empty() => {
                (format!("{topic} · {context}"), context.to_owned())
            }
            Some(context) => (
                format!("{topic} · {context}"),
                format!("{context} · {text}"),
            ),
            None => (topic.to_owned(), text),
        };
        let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        self.dir.add_entry(id, name.into(), subtitle, data)?;
        self.records.push(ModeSearchRecord {
            path: self.dir.child_path(id),
            name: name.into(),
            topic: topic.into(),
            category: self.id,
            search_text: format!(
                "{topic} {aliases} {label} {name} {id} {one_line} {topic} {aliases}"
            ),
            text,
        });
        Ok(())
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
