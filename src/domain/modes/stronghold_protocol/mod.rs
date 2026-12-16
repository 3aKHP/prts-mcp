//! Stronghold Protocol formal-season projection.

mod categories;
mod metadata;
mod operators;
mod relations;
mod stages;

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::app::DataView;
use crate::text::sanitizer::strip_html_tags;

use super::tree::{ModeDirectory, ModeEntry, ModeTree};
use super::{
    deserialize_null_default, read_mode_table, ModeEntryDetail, ModeNodeSummary, ModeProvider,
    ModeSearchRecord, MountedMode,
};

const MOUNT_NAME: &str = "卫戍协议";

pub(super) struct StrongholdProtocol;

impl ModeProvider for StrongholdProtocol {
    fn mount_id(&self) -> &'static str {
        "stronghold_protocol"
    }

    fn display_name(&self) -> &'static str {
        MOUNT_NAME
    }

    fn load(&self, view: &DataView) -> Result<Option<Arc<dyn MountedMode>>, String> {
        let Some(table) = read_mode_table::<ActivityTable>(view, "activity_table.json")? else {
            return Ok(None);
        };
        let Some(activity) = table.activity else {
            return Ok(None);
        };
        let metadata = table.auto_chess_data.unwrap_or_default();
        let mut seasons = activity.into_seasons();
        seasons.remove("act1vautochess");
        if seasons.is_empty() {
            return Ok(None);
        }

        let mut tree = ModeTree::new(self.mount_id(), self.display_name());
        let mut operator_names = BTreeMap::new();
        for (season_id, season) in seasons {
            let name = table
                .basic_info
                .get(&season_id)
                .and_then(|info| nonempty(info.name.as_deref()))
                .unwrap_or(MOUNT_NAME);
            let season_name = format!("{name} ({season_id})");
            let mut mount = SeasonMount {
                relations: relations::Relations::default(),
                dir: tree.root.add_dir(
                    &season_id,
                    &season_name,
                    metadata.subtitle(&season_id, season.version_id.as_deref()),
                )?,
                name: &season_name,
                records: &mut tree.records,
            };
            season.mount(&mut mount, view, &mut operator_names, &metadata)?;
        }
        tree.records.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        Ok(Some(Arc::new(tree)))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActivityTable {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    basic_info: BTreeMap<String, ActivityInfo>,
    activity: Option<ActivityBlocks>,
    auto_chess_data: Option<metadata::Metadata>,
}

#[derive(Deserialize)]
struct ActivityInfo {
    name: Option<String>,
}

#[derive(Deserialize)]
struct ActivityBlocks {
    #[serde(rename = "AUTOCHESS_SEASON")]
    seasons: Option<BTreeMap<String, Season>>,
    #[serde(rename = "AUTOCHESS")]
    versioned_seasons: Option<BTreeMap<String, BTreeMap<String, Season>>>,
}

impl ActivityBlocks {
    fn into_seasons(self) -> BTreeMap<String, Season> {
        let mut merged = self.seasons.unwrap_or_default();
        if let Some(versioned) = self.versioned_seasons {
            for (season_id, versions) in versioned {
                if let Some((version, mut season)) = versions
                    .into_iter()
                    .max_by(|(a, _), (b, _)| compare_version_keys(a, b))
                {
                    season.version_id = Some(version);
                    merged.insert(season_id, season);
                }
            }
        }
        merged
    }
}

fn compare_version_keys(a: &str, b: &str) -> std::cmp::Ordering {
    parse_version_key(a)
        .cmp(&parse_version_key(b))
        .then_with(|| a.cmp(b))
}

fn parse_version_key(key: &str) -> Vec<u32> {
    let trimmed = key.trim_start_matches(['v', 'V']);
    trimmed
        .split(['.', '_'])
        .filter(|part| !part.is_empty())
        .map(|part| part.parse::<u32>().unwrap_or(0))
        .collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Season {
    #[serde(skip)]
    version_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    effect_desc_param_data_dict: BTreeMap<String, categories::Parameters>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    effect_buff_info_data_dict: BTreeMap<String, serde_json::Value>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    stage_datas_dict: BTreeMap<String, stages::StageData>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    bond_info_dict: BTreeMap<String, categories::Bond>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    band_data_list_dict: BTreeMap<String, metadata::Band>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    char_shop_chess_datas: BTreeMap<String, operators::ShopChess>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    char_chess_data_dict: BTreeMap<String, operators::CharChess>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    garrison_data_dict: BTreeMap<String, operators::Garrison>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    trap_chess_data_dict: BTreeMap<String, categories::Trap>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    effect_info_data_dict: BTreeMap<String, categories::Effect>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    boss_info_dict: BTreeMap<String, metadata::Boss>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    mode_data_dict: BTreeMap<String, categories::Mode>,
}

impl Season {
    fn mount(
        mut self,
        mount: &mut SeasonMount<'_>,
        view: &DataView,
        operator_names: &mut BTreeMap<String, Option<String>>,
        metadata: &metadata::Metadata,
    ) -> Result<(), String> {
        categories::prepare(&mut self, &mut mount.relations);
        stages::mount(
            mount,
            std::mem::take(&mut self.stage_datas_dict),
            &self.mode_data_dict,
        )?;
        operators::mount(mount, &mut self, view, operator_names)?;
        metadata.mount(mount, &mut self, view)?;
        categories::mount(mount, self)
    }
}

// The upstream exporter also encodes empty arrays as empty objects.
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(from = "SourceList")]
struct StringList(Vec<String>);

#[derive(Deserialize)]
#[serde(untagged)]
enum SourceList {
    Array(Vec<String>),
    Empty(EmptyObject),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyObject {}

impl From<SourceList> for StringList {
    fn from(list: SourceList) -> Self {
        match list {
            SourceList::Array(values) => Self(values),
            SourceList::Empty(_) => Self::default(),
        }
    }
}

type Entry = Box<dyn ModeEntry>;

impl ModeEntry for Entry {
    fn detail(&self, view: &DataView, summary: &ModeNodeSummary) -> ModeEntryDetail {
        self.as_ref().detail(view, summary)
    }
}

struct TextEntry<T> {
    fields: T,
    body: String,
}

impl<T: Serialize + Send + Sync> ModeEntry for TextEntry<T> {
    fn detail(&self, _view: &DataView, summary: &ModeNodeSummary) -> ModeEntryDetail {
        ModeEntryDetail {
            summary: summary.clone(),
            fields: json!(self.fields),
            body: self.body.clone(),
            links: Vec::new(),
        }
    }
}

struct SeasonMount<'a> {
    relations: relations::Relations,
    dir: &'a mut ModeDirectory<Entry>,
    name: &'a str,
    records: &'a mut Vec<ModeSearchRecord>,
}

impl SeasonMount<'_> {
    fn category(
        &mut self,
        id: &'static str,
        label: &'static str,
        english: &'static str,
    ) -> Result<CategoryMount<'_>, String> {
        Ok(CategoryMount {
            relations: self.relations.take(id),
            dir: self.dir.add_dir(id, label, Some(english.into()))?,
            id,
            label,
            english,
            season: self.name,
            records: self.records,
        })
    }

    fn mount_text<T: Serialize + Send + Sync + 'static>(
        &mut self,
        category: (&'static str, &'static str, &'static str),
        entries: BTreeMap<String, T>,
        describe: impl Fn(&str, &mut T) -> (String, String),
    ) -> Result<(), String> {
        if entries.is_empty() {
            return Ok(());
        }
        let mut dir = self.category(category.0, category.1, category.2)?;
        for (id, mut fields) in entries {
            let (name, body) = describe(&id, &mut fields);
            let text = search_summary(&body);
            dir.add(&id, name, text, TextEntry { fields, body })?;
        }
        Ok(())
    }
}

struct CategoryMount<'a> {
    relations: relations::CategoryRelations,
    dir: &'a mut ModeDirectory<Entry>,
    id: &'static str,
    label: &'static str,
    english: &'static str,
    season: &'a str,
    records: &'a mut Vec<ModeSearchRecord>,
}

impl CategoryMount<'_> {
    fn add(
        &mut self,
        id: &str,
        name: String,
        text: String,
        entry: impl ModeEntry + 'static,
    ) -> Result<(), String> {
        self.add_with_terms(id, name, text, None, entry)
    }

    fn add_with_terms(
        &mut self,
        id: &str,
        name: String,
        text: String,
        terms: Option<&str>,
        entry: impl ModeEntry + 'static,
    ) -> Result<(), String> {
        let Self {
            season,
            label,
            english,
            ..
        } = *self;
        let entry_terms = if name == id {
            name.clone()
        } else {
            format!("{name} {id}")
        };
        let indexed = terms.unwrap_or(&text);
        let search_text = format!(
            "{MOUNT_NAME} {season} {label} {entry_terms} {indexed} {season} {MOUNT_NAME} {english}"
        );
        self.records.push(ModeSearchRecord {
            path: self.dir.child_path(id),
            name: name.clone(),
            topic: season.into(),
            category: self.id,
            search_text,
            text,
        });
        let entry: Entry = Box::new(entry);
        let entry = relations::attach(entry, self.relations.remove(id).unwrap_or_default());
        self.dir.add_entry(id, name, season.into(), entry)
    }
}

fn nonempty(text: Option<&str>) -> Option<&str> {
    text.map(str::trim).filter(|text| !text.is_empty())
}

fn clean_text(text: &str) -> String {
    // Game text uses literal brackets for conditions and names, including
    // nested rich text inside conditions. Keep the contents visible in Markdown.
    let mut clean = String::with_capacity(text.len());
    let mut remaining = text;
    while let Some(at) = remaining.find(['<', '>']) {
        clean.push_str(&remaining[..at]);
        let bracketed = &remaining[at..];
        remaining = &bracketed[1..];
        if bracketed.starts_with('<') {
            if let Some(end) = remaining
                .find(['<', '>'])
                .filter(|&end| remaining.as_bytes()[end] == b'>' && is_rich_tag(&remaining[..end]))
            {
                clean.push_str(&strip_html_tags(&bracketed[..end + 2]));
                remaining = &remaining[end + 1..];
                continue;
            }
            clean.push('〈');
        } else {
            clean.push('〉');
        }
    }
    clean.push_str(remaining);
    clean.replace("\\n", "\n").trim().to_owned()
}

fn is_rich_tag(tag: &str) -> bool {
    if tag == "/" || tag.starts_with(['@', '$']) {
        return true;
    }
    let name = tag
        .trim_start_matches('/')
        .split([' ', '/', '\t', '='])
        .next()
        .unwrap_or("");
    ["b", "i", "u", "em", "strong", "font", "span", "br", "color"]
        .iter()
        .any(|tag| tag.eq_ignore_ascii_case(name))
}

fn clean_optional(text: Option<String>) -> Option<String> {
    text.map(|text| clean_text(&text))
        .filter(|text| !text.is_empty())
}

fn search_summary(body: &str) -> String {
    body.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use std::cmp::Ordering;

    use super::{clean_text, compare_version_keys};

    #[test]
    fn strips_unity_color_tags_and_preserves_conditions() {
        assert_eq!(clean_text("<color=#FF0000>text</color>"), "text");
        assert_eq!(
            clean_text("<condition <color=#FF0000>text</color>>"),
            "〈condition text〉"
        );
    }

    #[test]
    fn orders_autochess_version_keys_semantically() {
        assert_eq!(compare_version_keys("V3_1_1", "V3_1"), Ordering::Greater);
        assert_eq!(compare_version_keys("V3_2", "V3_1_1"), Ordering::Greater);
        assert_eq!(compare_version_keys("V3_10", "V3_2"), Ordering::Greater);
    }
}
