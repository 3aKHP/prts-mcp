//! Dual-view VFS mount for Stronghold Protocol seasons and explicit versions.

use std::collections::BTreeMap;

use crate::domain::view::DataView;

use super::super::{
    valid_segment, DirLookup, EntryLookup, ModeNodeSummary, ModeNodeType, ModeSearchRecord,
    MountedMode,
};
use super::{Entry, MOUNT_NAME};

const MOUNT_PATH: &str = "/stronghold_protocol";

pub(super) struct StrongholdMounted {
    seasons: BTreeMap<String, MountedSeason>,
    default_records: Vec<ModeSearchRecord>,
    version_records: BTreeMap<String, Vec<ModeSearchRecord>>,
}

impl StrongholdMounted {
    pub(super) fn new(
        seasons: BTreeMap<String, MountedSeason>,
        default_records: Vec<ModeSearchRecord>,
        version_records: BTreeMap<String, Vec<ModeSearchRecord>>,
    ) -> Self {
        Self {
            seasons,
            default_records,
            version_records,
        }
    }
}

pub(super) struct MountedSeason {
    pub summary: ModeNodeSummary,
    pub default_topic: String,
    pub content: SeasonContent,
}

impl MountedSeason {
    fn default_version(&self) -> &MountedVersion {
        match &self.content {
            SeasonContent::Unversioned(version) => version,
            SeasonContent::Versioned {
                versions, latest, ..
            } => &versions[*latest].version,
        }
    }

    fn version(&self, id: &str) -> Option<&VersionEntry> {
        match &self.content {
            SeasonContent::Unversioned(_) => None,
            SeasonContent::Versioned {
                versions, by_id, ..
            } => by_id.get(id).map(|&index| &versions[index]),
        }
    }
}

pub(super) enum SeasonContent {
    Unversioned(MountedVersion),
    Versioned {
        versions_summary: ModeNodeSummary,
        /// Ordered ascending by `compare_version_keys`.
        versions: Vec<VersionEntry>,
        /// Index of the default (highest semantic) version in `versions`.
        latest: usize,
        by_id: BTreeMap<String, usize>,
    },
}

pub(super) struct VersionEntry {
    pub summary: ModeNodeSummary,
    pub topic: String,
    pub version: MountedVersion,
}

#[derive(Default)]
pub(super) struct MountedVersion {
    categories: BTreeMap<&'static str, MountedCategory>,
}

impl MountedVersion {
    pub(super) fn category_count(&self) -> usize {
        self.categories.len()
    }

    pub(super) fn add_category(
        &mut self,
        parent_path: &str,
        id: &'static str,
        label: &'static str,
        english: &'static str,
    ) -> Result<&mut MountedCategory, String> {
        if !valid_segment(id) {
            return Err(format!("玩法数据 {parent_path} 包含无效 ID：{id:?}。"));
        }
        match self.categories.entry(id) {
            std::collections::btree_map::Entry::Vacant(slot) => Ok(slot.insert(MountedCategory {
                id,
                label,
                english,
                entries: BTreeMap::new(),
            })),
            std::collections::btree_map::Entry::Occupied(_) => {
                Err(format!("玩法数据 {parent_path} 包含重复 ID：{id:?}。"))
            }
        }
    }

    fn list_categories(&self, base_path: &str) -> Vec<ModeNodeSummary> {
        self.categories
            .values()
            .map(|cat| ModeNodeSummary {
                path: format!("{base_path}/{}", cat.id),
                kind: ModeNodeType::Dir,
                name: cat.label.to_owned(),
                subtitle: Some(cat.english.to_owned()),
                count: Some(cat.entries.len()),
            })
            .collect()
    }

    fn list_dir(&self, base_path: &str, topic: &str, rest: &[&str]) -> DirLookup {
        match rest {
            [] => DirLookup::Found(self.list_categories(base_path)),
            [cat_id] => match self.categories.get(*cat_id) {
                Some(cat) => DirLookup::Found(
                    cat.entries
                        .iter()
                        .map(|(id, item)| ModeNodeSummary {
                            path: format!("{base_path}/{cat_id}/{id}"),
                            kind: ModeNodeType::Entry,
                            name: item.name.clone(),
                            subtitle: Some(topic.to_owned()),
                            count: None,
                        })
                        .collect(),
                ),
                None => DirLookup::NotFound,
            },
            [cat_id, entry_id] => match self
                .categories
                .get(*cat_id)
                .and_then(|cat| cat.entries.get(*entry_id))
            {
                Some(_) => DirLookup::IsEntry(format!("{base_path}/{cat_id}/{entry_id}")),
                None => DirLookup::NotFound,
            },
            _ => DirLookup::NotFound,
        }
    }

    fn get_entry(
        &self,
        view: &DataView,
        base_path: &str,
        topic: &str,
        rest: &[&str],
    ) -> EntryLookup {
        match rest {
            [] => EntryLookup::IsDir(base_path.to_owned()),
            [cat_id] => {
                if self.categories.contains_key(*cat_id) {
                    EntryLookup::IsDir(format!("{base_path}/{cat_id}"))
                } else {
                    EntryLookup::NotFound
                }
            }
            [cat_id, entry_id] => match self
                .categories
                .get(*cat_id)
                .and_then(|cat| cat.entries.get(*entry_id))
            {
                Some(item) => {
                    let summary = ModeNodeSummary {
                        path: format!("{base_path}/{cat_id}/{entry_id}"),
                        kind: ModeNodeType::Entry,
                        name: item.name.clone(),
                        subtitle: Some(topic.to_owned()),
                        count: None,
                    };
                    EntryLookup::Found(item.entry.detail(view, &summary))
                }
                None => EntryLookup::NotFound,
            },
            _ => EntryLookup::NotFound,
        }
    }
}

pub(super) struct MountedCategory {
    id: &'static str,
    label: &'static str,
    english: &'static str,
    entries: BTreeMap<String, MountedItem>,
}

impl MountedCategory {
    pub(super) fn insert(
        &mut self,
        category_path: &str,
        id: &str,
        name: String,
        entry: Entry,
    ) -> Result<(), String> {
        if !valid_segment(id) {
            return Err(format!("玩法数据 {category_path} 包含无效 ID：{id:?}。"));
        }
        match self.entries.entry(id.to_owned()) {
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert(MountedItem { name, entry });
                Ok(())
            }
            std::collections::btree_map::Entry::Occupied(_) => {
                Err(format!("玩法数据 {category_path} 包含重复 ID：{id:?}。"))
            }
        }
    }
}

struct MountedItem {
    name: String,
    entry: Entry,
}

impl MountedMode for StrongholdMounted {
    fn mount_summary(&self) -> ModeNodeSummary {
        ModeNodeSummary {
            path: MOUNT_PATH.to_owned(),
            kind: ModeNodeType::Dir,
            name: MOUNT_NAME.to_owned(),
            subtitle: None,
            count: Some(self.seasons.len()),
        }
    }

    fn list_dir(&self, segments: &[&str]) -> Result<DirLookup, String> {
        Ok(match segments {
            [] => DirLookup::Found(
                self.seasons
                    .values()
                    .map(|season| season.summary.clone())
                    .collect(),
            ),
            [season_id] => {
                let Some(season) = self.seasons.get(*season_id) else {
                    return Ok(DirLookup::NotFound);
                };
                let mut items = season
                    .default_version()
                    .list_categories(&season.summary.path);
                if let SeasonContent::Versioned {
                    versions_summary, ..
                } = &season.content
                {
                    items.push(versions_summary.clone());
                    items.sort_by(|a, b| a.path.cmp(&b.path));
                }
                DirLookup::Found(items)
            }
            [season_id, "versions"] => match self.seasons.get(*season_id).map(|s| &s.content) {
                Some(SeasonContent::Versioned { versions, .. }) => {
                    DirLookup::Found(versions.iter().map(|v| v.summary.clone()).collect())
                }
                _ => DirLookup::NotFound,
            },
            [season_id, "versions", version_id, rest @ ..] => {
                let Some(entry) = self
                    .seasons
                    .get(*season_id)
                    .and_then(|s| s.version(version_id))
                else {
                    return Ok(DirLookup::NotFound);
                };
                entry
                    .version
                    .list_dir(&entry.summary.path, &entry.topic, rest)
            }
            [season_id, rest @ ..] => {
                let Some(season) = self.seasons.get(*season_id) else {
                    return Ok(DirLookup::NotFound);
                };
                season
                    .default_version()
                    .list_dir(&season.summary.path, &season.default_topic, rest)
            }
        })
    }

    fn get_entry(&self, view: &DataView, segments: &[&str]) -> Result<EntryLookup, String> {
        Ok(match segments {
            [] => EntryLookup::IsDir(MOUNT_PATH.to_owned()),
            [season_id] => self
                .seasons
                .get(*season_id)
                .map_or(EntryLookup::NotFound, |s| {
                    EntryLookup::IsDir(s.summary.path.clone())
                }),
            [season_id, "versions"] => match self.seasons.get(*season_id).map(|s| &s.content) {
                Some(SeasonContent::Versioned {
                    versions_summary, ..
                }) => EntryLookup::IsDir(versions_summary.path.clone()),
                _ => EntryLookup::NotFound,
            },
            [season_id, "versions", version_id, rest @ ..] => {
                let Some(entry) = self
                    .seasons
                    .get(*season_id)
                    .and_then(|s| s.version(version_id))
                else {
                    return Ok(EntryLookup::NotFound);
                };
                entry
                    .version
                    .get_entry(view, &entry.summary.path, &entry.topic, rest)
            }
            [season_id, rest @ ..] => {
                let Some(season) = self.seasons.get(*season_id) else {
                    return Ok(EntryLookup::NotFound);
                };
                season.default_version().get_entry(
                    view,
                    &season.summary.path,
                    &season.default_topic,
                    rest,
                )
            }
        })
    }

    fn search_records(&self) -> &[ModeSearchRecord] {
        &self.default_records
    }

    fn search_records_for(&self, segments: &[&str]) -> &[ModeSearchRecord] {
        if let [season_id, "versions", ..] = segments {
            self.version_records
                .get(*season_id)
                .map_or(&[], Vec::as_slice)
        } else {
            &self.default_records
        }
    }
}
