//! Stronghold Protocol formal-season projection.

mod archive;
mod categories;
mod metadata;
mod mounted;
mod operators;
mod relations;
mod stages;

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::domain::view::DataView;
use crate::text::sanitizer::strip_html_tags;

use super::tree::ModeEntry;
use super::{
    deserialize_null_default, read_mode_table, valid_segment, ModeEntryDetail, ModeNodeSummary,
    ModeNodeType, ModeProvider, ModeSearchRecord, MountedMode,
};

use self::mounted::{
    MountedCategory, MountedSeason, MountedVersion, SeasonContent, StrongholdMounted, VersionEntry,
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
        let table =
            read_mode_table::<ActivityTable>(view, "activity_table.json")?.unwrap_or_default();
        let mut sources = table.into_sources();
        archive::supplement(view, &mut sources)?;
        if sources.is_empty() {
            return Ok(None);
        }

        let mut mounted_seasons = BTreeMap::new();
        let mut default_records = Vec::new();
        let mut version_records = BTreeMap::new();
        let mut operator_names = BTreeMap::new();

        for (season_id, (info, source)) in sources {
            if !valid_segment(&season_id) {
                return Err(format!(
                    "玩法数据 /stronghold_protocol 包含无效 ID：{season_id:?}。"
                ));
            }
            let base_name = nonempty(info.name.as_deref()).unwrap_or(MOUNT_NAME);
            let default_topic = format!("{base_name} ({season_id})");
            let season_path = format!("/stronghold_protocol/{season_id}");

            let season = match source {
                SeasonSource::Unversioned(season) => {
                    let mut mounted = MountedVersion::default();
                    let mut mount = SeasonMount {
                        relations: relations::Relations::default(),
                        version: &mut mounted,
                        default_path: &season_path,
                        default_topic: &default_topic,
                        explicit: None,
                        is_default: true,
                        default_records: &mut default_records,
                        version_records: None,
                    };
                    season.mount(&mut mount, view, &mut operator_names)?;
                    MountedSeason {
                        summary: ModeNodeSummary {
                            path: season_path,
                            kind: ModeNodeType::Dir,
                            name: default_topic.clone(),
                            subtitle: None,
                            count: Some(mounted.category_count()),
                        },
                        default_topic,
                        content: SeasonContent::Unversioned(mounted),
                    }
                }
                SeasonSource::Versioned(versions) => {
                    let mut ordered: Vec<_> = versions.into_iter().collect();
                    ordered.sort_by(|(a, _), (b, _)| compare_version_keys(a, b));
                    let latest = ordered.len() - 1;
                    let latest_id = ordered[latest].0.clone();
                    let subtitle = ordered[latest]
                        .1
                        .metadata
                        .subtitle(&season_id, Some(&latest_id));
                    let versions_path = format!("{season_path}/versions");

                    let mut season_version_records = Vec::new();
                    let mut mounted_versions = Vec::with_capacity(ordered.len());
                    let mut by_id = BTreeMap::new();

                    for (index, (version_id, season)) in ordered.into_iter().enumerate() {
                        if !valid_segment(&version_id) {
                            return Err(format!(
                                "玩法数据 {versions_path} 包含无效 ID：{version_id:?}。"
                            ));
                        }
                        let is_default = index == latest;
                        let version_path = format!("{versions_path}/{version_id}");
                        let version_topic = format!("{base_name} ({season_id} · {version_id})");
                        let mut mounted = MountedVersion::default();
                        let mut records = Vec::new();
                        let mut mount = SeasonMount {
                            relations: relations::Relations::default(),
                            version: &mut mounted,
                            default_path: &season_path,
                            default_topic: &default_topic,
                            explicit: Some((&version_path, &version_topic)),
                            is_default,
                            default_records: &mut default_records,
                            version_records: Some(&mut records),
                        };
                        let version_subtitle =
                            season
                                .metadata
                                .version_subtitle(&season_id, &version_id, is_default);
                        season.mount(&mut mount, view, &mut operator_names)?;
                        records.sort_unstable_by(|a, b| a.path.cmp(&b.path));
                        season_version_records.extend(records);

                        let summary = ModeNodeSummary {
                            path: version_path,
                            kind: ModeNodeType::Dir,
                            name: version_id.clone(),
                            subtitle: version_subtitle,
                            count: Some(mounted.category_count()),
                        };
                        by_id.insert(version_id, index);
                        mounted_versions.push(VersionEntry {
                            summary,
                            topic: version_topic,
                            version: mounted,
                        });
                    }

                    let default_count = mounted_versions[latest].version.category_count() + 1;
                    let versions_subtitle = format!(
                        "共 {} 个版本，默认 {latest_id}。将本目录路径作为 search 的 path_prefix 可跨版本搜索。",
                        mounted_versions.len()
                    );
                    let versions_summary = ModeNodeSummary {
                        path: versions_path,
                        kind: ModeNodeType::Dir,
                        name: "版本".to_owned(),
                        subtitle: Some(versions_subtitle),
                        count: Some(mounted_versions.len()),
                    };
                    version_records.insert(season_id.clone(), season_version_records);
                    MountedSeason {
                        summary: ModeNodeSummary {
                            path: season_path,
                            kind: ModeNodeType::Dir,
                            name: default_topic.clone(),
                            subtitle,
                            count: Some(default_count),
                        },
                        default_topic,
                        content: SeasonContent::Versioned {
                            versions_summary,
                            versions: mounted_versions,
                            latest,
                            by_id,
                        },
                    }
                }
            };
            mounted_seasons.insert(season_id, season);
        }

        default_records.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        Ok(Some(Arc::new(StrongholdMounted::new(
            mounted_seasons,
            default_records,
            version_records,
        ))))
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActivityTable {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    basic_info: BTreeMap<String, ActivityInfo>,
    activity: Option<ActivityBlocks>,
    auto_chess_data: Option<metadata::Metadata>,
}

#[derive(Default, Deserialize)]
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

// All live payloads share a single metadata table. Each archived payload owns its snapshot.
struct ScopedSeason {
    payload: Season,
    metadata: Arc<metadata::Metadata>,
}

enum SeasonSource {
    Unversioned(Box<ScopedSeason>),
    Versioned(BTreeMap<String, ScopedSeason>),
}

impl ActivityTable {
    fn into_sources(mut self) -> BTreeMap<String, (ActivityInfo, SeasonSource)> {
        let mut sources = BTreeMap::new();
        let Some(activity) = self.activity else {
            return sources;
        };
        let metadata = Arc::new(self.auto_chess_data.unwrap_or_default());
        let live = |payload| ScopedSeason {
            payload,
            metadata: Arc::clone(&metadata),
        };
        for (id, versions) in activity.versioned_seasons.unwrap_or_default() {
            if id == "act1vautochess" || versions.is_empty() {
                continue;
            }
            let info = self.basic_info.remove(&id).unwrap_or_default();
            let versions = versions
                .into_iter()
                .map(|(key, payload)| (key, live(payload)))
                .collect();
            sources.insert(id, (info, SeasonSource::Versioned(versions)));
        }
        for (id, season) in activity.seasons.unwrap_or_default() {
            if id == "act1vautochess" || sources.contains_key(&id) {
                continue;
            }
            let info = self.basic_info.remove(&id).unwrap_or_default();
            sources.insert(
                id,
                (info, SeasonSource::Unversioned(Box::new(live(season)))),
            );
        }
        sources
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

impl ScopedSeason {
    fn mount(
        self,
        mount: &mut SeasonMount<'_>,
        view: &DataView,
        operator_names: &mut BTreeMap<String, Option<String>>,
    ) -> Result<(), String> {
        let mut season = self.payload;
        categories::prepare(&mut season, &mut mount.relations);
        stages::mount(
            mount,
            std::mem::take(&mut season.stage_datas_dict),
            &season.mode_data_dict,
        )?;
        operators::mount(mount, &mut season, view, operator_names)?;
        self.metadata.mount(mount, &mut season, view)?;
        categories::mount(mount, season)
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

type Entry = Arc<dyn ModeEntry>;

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
    version: &'a mut MountedVersion,
    default_path: &'a str,
    default_topic: &'a str,
    explicit: Option<(&'a str, &'a str)>,
    is_default: bool,
    default_records: &'a mut Vec<ModeSearchRecord>,
    version_records: Option<&'a mut Vec<ModeSearchRecord>>,
}

impl SeasonMount<'_> {
    fn category(
        &mut self,
        id: &'static str,
        label: &'static str,
        english: &'static str,
    ) -> Result<CategoryMount<'_>, String> {
        let error_parent = self.explicit.map_or(self.default_path, |(path, _)| path);
        let category = self
            .version
            .add_category(error_parent, id, label, english)?;
        Ok(CategoryMount {
            relations: self.relations.take(id),
            category,
            id,
            label,
            english,
            default_path: self.default_path,
            default_topic: self.default_topic,
            explicit: self.explicit,
            is_default: self.is_default,
            default_records: self.default_records,
            version_records: self.version_records.as_deref_mut(),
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
    category: &'a mut MountedCategory,
    id: &'static str,
    label: &'static str,
    english: &'static str,
    default_path: &'a str,
    default_topic: &'a str,
    explicit: Option<(&'a str, &'a str)>,
    is_default: bool,
    default_records: &'a mut Vec<ModeSearchRecord>,
    version_records: Option<&'a mut Vec<ModeSearchRecord>>,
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
        let entry_terms = if name == id {
            name.clone()
        } else {
            format!("{name} {id}")
        };
        let indexed = terms.unwrap_or(&text);
        let label = self.label;
        let english = self.english;
        let cat_id = self.id;

        if let (Some((version_path, version_topic)), Some(records)) =
            (self.explicit, self.version_records.as_deref_mut())
        {
            let search_text = format!(
                "{MOUNT_NAME} {version_topic} {label} {entry_terms} {indexed} {version_topic} {MOUNT_NAME} {english}"
            );
            records.push(ModeSearchRecord {
                path: format!("{version_path}/{cat_id}/{id}"),
                name: name.clone(),
                topic: version_topic.to_owned(),
                category: cat_id,
                search_text,
                text: text.clone(),
            });
        }

        if self.is_default {
            let default_topic = self.default_topic;
            let search_text = format!(
                "{MOUNT_NAME} {default_topic} {label} {entry_terms} {indexed} {default_topic} {MOUNT_NAME} {english}"
            );
            self.default_records.push(ModeSearchRecord {
                path: format!("{}/{cat_id}/{id}", self.default_path),
                name: name.clone(),
                topic: default_topic.to_owned(),
                category: cat_id,
                search_text,
                text,
            });
        }

        let error_cat_path = format!(
            "{}/{cat_id}",
            self.explicit.map_or(self.default_path, |(path, _)| path)
        );
        let entry: Entry = Arc::new(entry);
        let entry = relations::attach(entry, self.relations.remove(id).unwrap_or_default());
        self.category.insert(&error_cat_path, id, name, entry)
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
