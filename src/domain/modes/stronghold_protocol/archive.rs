//! Validate the optional history before resolving conflicts with the live activity table.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::de::{value::MapAccessDeserializer, IgnoredAny, MapAccess, Visitor};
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
    #[serde(rename = "releaseTag")]
    _release_tag: IgnoredAny,
    #[serde(rename = "versionId")]
    _version_id: IgnoredAny,
    #[serde(rename = "publicationRevision")]
    _publication_revision: IgnoredAny,
    #[serde(rename = "activityTableSha256")]
    _activity_table_sha256: IgnoredAny,
    #[serde(rename = "firstCaptured")]
    _first_captured: IgnoredAny,
    #[serde(rename = "lastVerified")]
    _last_verified: IgnoredAny,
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

pub(super) fn supplement(
    view: &DataView,
    sources: &mut BTreeMap<String, (ActivityInfo, SeasonSource)>,
) -> Result<(), String> {
    let Some(Object(archive)) = read_mode_table::<ArchiveFile>(view, FILE)? else {
        return Ok(());
    };
    if archive.schema_version != SCHEMA {
        return Err(format!(
            "玩法数据 {FILE} 的 schemaVersion 必须为 {SCHEMA}。"
        ));
    }
    for (id, Object(season)) in archive.seasons {
        if !valid_segment(&id) || id == "act1vautochess" {
            return Err(format!("玩法数据 {FILE} 包含无效赛季 ID：{id:?}。"));
        }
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
                if versions.is_empty() {
                    return Err(format!("玩法数据 {FILE} 的赛季 {id} 缺少版本。"));
                }
                if let Some(key) = versions.keys().find(|key| !valid_segment(key)) {
                    return Err(format!(
                        "玩法数据 {FILE} 的赛季 {id} 包含无效版本 ID：{key:?}。"
                    ));
                }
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
