//! Validate the optional history before resolving conflicts with the live activity table.

use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::sync::Arc;

use serde::de::{value::MapAccessDeserializer, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};

use super::metadata::Metadata;
use super::{
    read_mode_table, valid_segment, ActivityInfo, DataView, ScopedSeason, Season, SeasonSource,
};

const FILE: &str = "_akdp/stronghold_protocol.json";
const SCHEMA: &str = "prts-mcp-stronghold-archive/v1";

type ArchiveFile = Object<Archive>;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Archive {
    schema_version: String,
    seasons: BTreeMap<String, Object<ArchivedSeason>>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all_fields = "camelCase")]
enum ArchivedSeason {
    #[serde(rename = "AUTOCHESS_SEASON")]
    Unversioned {
        basic_info: Object<ActivityInfo>,
        #[serde(rename = "source")]
        _source: Object<Source>,
        auto_chess_data: Object<Metadata>,
        season: Object<Box<Season>>,
    },
    #[serde(rename = "AUTOCHESS")]
    Versioned {
        basic_info: Object<ActivityInfo>,
        versions: BTreeMap<String, Object<ArchivedVersion>>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArchivedVersion {
    #[serde(rename = "source")]
    _source: Object<Source>,
    auto_chess_data: Object<Metadata>,
    payload: Object<Season>,
}

// Provenance is required, but never used to resolve VFS names or links.
#[derive(Deserialize)]
struct Source {
    #[serde(rename = "releaseTag", deserialize_with = "source_string")]
    _release_tag: String,
    #[serde(rename = "versionId", deserialize_with = "source_string")]
    _version_id: String,
    #[serde(rename = "publicationRevision")]
    _publication_revision: NonZeroU64,
    #[serde(rename = "activityTableSha256", deserialize_with = "source_string")]
    _activity_table_sha256: String,
    #[serde(rename = "firstCaptured", deserialize_with = "source_string")]
    _first_captured: String,
    #[serde(rename = "lastVerified", deserialize_with = "source_string")]
    _last_verified: String,
}

fn source_string<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    if value.trim().is_empty() {
        return Err(serde::de::Error::custom(
            "expected a non-empty source string",
        ));
    }
    Ok(value)
}

// Serde also accepts positional arrays for structs. The archive requires JSON
// objects, including for payloads whose individual fields are all optional.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor<T>(std::marker::PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for ObjectVisitor<T> {
            type Value = Object<T>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }

        deserializer.deserialize_map(ObjectVisitor(std::marker::PhantomData))
    }
}

impl Season {
    fn validate_entry_ids(&self) -> Result<(), String> {
        fn check<T>(category: &str, entries: &BTreeMap<String, T>) -> Result<(), String> {
            if let Some(id) = entries.keys().find(|id| !valid_segment(id)) {
                return Err(format!("{category} 包含无效 ID：{id:?}。"));
            }
            Ok(())
        }

        // Only keys projected as VFS entries by ScopedSeason::mount are path segments.
        check("stages", &self.stage_datas_dict)?;
        check("operators", &self.char_shop_chess_datas)?;
        check("garrisons", &self.garrison_data_dict)?;
        check("bands", &self.band_data_list_dict)?;
        check("bosses", &self.boss_info_dict)?;
        check("traps", &self.trap_chess_data_dict)?;
        check("bonds", &self.bond_info_dict)?;
        check("effects", &self.effect_info_data_dict)?;
        check("modes", &self.mode_data_dict)
    }
}

impl Archive {
    // Validate the entire archive before live precedence can discard any payload.
    fn validate(&self) -> Result<(), String> {
        if self.schema_version != SCHEMA {
            return Err(format!(
                "玩法数据 {FILE} 的 schemaVersion 必须为 {SCHEMA}。"
            ));
        }
        for (id, Object(season)) in &self.seasons {
            if !valid_segment(id) || id == "act1vautochess" {
                return Err(format!("玩法数据 {FILE} 包含无效赛季 ID：{id:?}。"));
            }
            match season {
                ArchivedSeason::Unversioned { season, .. } => {
                    season
                        .0
                        .validate_entry_ids()
                        .map_err(|e| format!("玩法数据 {FILE} 的赛季 {id}/{e}"))?;
                }
                ArchivedSeason::Versioned { versions, .. } => {
                    if versions.is_empty() {
                        return Err(format!("玩法数据 {FILE} 的赛季 {id} 缺少版本。"));
                    }
                    for (key, Object(version)) in versions {
                        if !valid_segment(key) {
                            return Err(format!(
                                "玩法数据 {FILE} 的赛季 {id} 包含无效版本 ID：{key:?}。"
                            ));
                        }
                        version.payload.0.validate_entry_ids().map_err(|e| {
                            format!("玩法数据 {FILE} 的赛季 {id}/versions/{key}/{e}")
                        })?;
                    }
                }
            }
        }
        Ok(())
    }
}

pub(super) fn supplement(
    view: &DataView,
    sources: &mut BTreeMap<String, (ActivityInfo, SeasonSource)>,
) -> Result<(), String> {
    let Some(Object(archive)) = read_mode_table::<ArchiveFile>(view, FILE)? else {
        return Ok(());
    };
    archive.validate()?;
    for (id, Object(season)) in archive.seasons {
        match season {
            ArchivedSeason::Unversioned {
                basic_info,
                auto_chess_data,
                season,
                ..
            } => {
                sources.entry(id).or_insert_with(|| {
                    (
                        basic_info.0,
                        SeasonSource::Unversioned(Box::new(ScopedSeason {
                            payload: *season.0,
                            metadata: Arc::new(auto_chess_data.0),
                        })),
                    )
                });
            }
            ArchivedSeason::Versioned {
                basic_info,
                versions,
            } => {
                // A live season owns its name and kind, even when we restore retired versions.
                let (_, source) = sources
                    .entry(id)
                    .or_insert_with(|| (basic_info.0, SeasonSource::Versioned(BTreeMap::new())));
                if let SeasonSource::Versioned(mounted) = source {
                    for (key, Object(version)) in versions {
                        mounted.entry(key).or_insert_with(|| ScopedSeason {
                            payload: version.payload.0,
                            metadata: Arc::new(version.auto_chess_data.0),
                        });
                    }
                }
            }
        }
    }
    Ok(())
}
