//! Zip validation hooks — ports of `datasets.ts:missingEntries` /
//! `validateStoryjsonZip` and `releaseActivation.ts:validateArchiveZip`.
//!
//! All validators return the list of missing/invalid entries (empty = valid)
//! or an Err message when the zip itself cannot be opened (the caller turns
//! that into "{basename} is not a valid zip: …").

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::Value;

use crate::storage::ZipStore;

fn open_archive(zip_path: &Path) -> Result<zip::ZipArchive<std::fs::File>, String> {
    let file = std::fs::File::open(zip_path).map_err(|e| not_a_zip(zip_path, &e.to_string()))?;
    let archive = zip::ZipArchive::new(file).map_err(|e| not_a_zip(zip_path, &e.to_string()))?;
    // Admission covers every member, including directories and optional files.
    for index in 0..archive.len() {
        let entry = archive.by_index_data(index).map_err(|e| e.to_string())?;
        let name = entry.name().map_err(|e| e.to_string())?;
        super::normalize_zip_member_name(&name, entry.is_dir()).map_err(|e| e.to_string())?;
        ZipStore::check_entry_size(entry.size()).map_err(|e| e.to_string())?;
    }
    Ok(archive)
}

fn not_a_zip(zip_path: &Path, message: &str) -> String {
    format!(
        "{} is not a valid zip: {message}",
        zip_path
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default()
    )
}

fn entry_names(archive: &mut zip::ZipArchive<std::fs::File>) -> Result<Vec<String>, String> {
    (0..archive.len())
        .filter_map(|i| {
            archive.by_index(i).ok().map(|entry| {
                entry
                    .name()
                    .map(|name| name.into_owned())
                    .map_err(|e| e.to_string())
            })
        })
        .collect()
}

fn read_entry(archive: &mut zip::ZipArchive<std::fs::File>, name: &str) -> Result<Vec<u8>, String> {
    let entry = archive
        .by_name(name)
        .map_err(|_| format!("entry {name} missing"))?;
    let mut bytes = Vec::new();
    ZipStore::copy_entry(entry, &mut bytes).map_err(|e| e.to_string())?;
    Ok(bytes)
}

/// `validateArchiveZip`: required entries must exist as file entries.
pub fn validate_archive_zip(
    zip_path: &Path,
    required_files: &[String],
) -> Result<Vec<String>, String> {
    let mut archive = open_archive(zip_path)?;
    let names: BTreeSet<String> = entry_names(&mut archive)?
        .into_iter()
        .filter(|name| !name.ends_with('/'))
        .collect();
    Ok(required_files
        .iter()
        .filter(|f| !names.contains(f.as_str()))
        .cloned()
        .collect())
}

const STORYJSON_REVIEW_TABLE: &str = "zh_CN/gamedata/excel/story_review_table.json";
const STORYJSON_SUPPLEMENT: &str = "zh_CN/story_supplement.json";

/// `validateStoryjsonZip`: the two base files plus every story chapter the
/// review table (and the optional supplement catalog) references must exist.
pub fn validate_storyjson_zip(zip_path: &Path) -> Result<Vec<String>, String> {
    let mut archive = open_archive(zip_path)?;
    let names: BTreeSet<String> = archive
        .file_names()
        .map(|name| name.map(|n| n.into_owned()).map_err(|e| e.to_string()))
        .collect::<Result<_, _>>()?;
    let mut missing: Vec<String> = Vec::new();
    for required in [STORYJSON_REVIEW_TABLE, "zh_CN/storyinfo.json"] {
        if !names.contains(required) {
            missing.push(required.to_string());
        }
    }
    if missing.contains(&STORYJSON_REVIEW_TABLE.to_string()) {
        return Ok(missing);
    }

    let table: Value = match read_entry(&mut archive, STORYJSON_REVIEW_TABLE)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
    {
        Some(v) => v,
        None => {
            // TS appends the raw parse error text; the wording is a
            // dependency detail (D-003), the "unreadable" classification is
            // the contract.
            missing.push(format!("{STORYJSON_REVIEW_TABLE} is unreadable"));
            return Ok(missing);
        }
    };

    let mut story_paths: BTreeSet<String> = BTreeSet::new();
    let story_path = |key: &str| format!("zh_CN/gamedata/story/{key}.json");
    if let Some(entries) = table.as_object() {
        for entry in entries.values() {
            let Some(unlocks) = entry.get("infoUnlockDatas").and_then(|v| v.as_array()) else {
                continue;
            };
            for data in unlocks {
                if let Some(key) = data.get("storyTxt").and_then(|v| v.as_str()) {
                    if !key.is_empty() {
                        story_paths.insert(story_path(key));
                    }
                }
            }
        }
    }

    if names.contains(STORYJSON_SUPPLEMENT) {
        let supplement: Value = match read_entry(&mut archive, STORYJSON_SUPPLEMENT)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        {
            Some(v) => v,
            None => {
                missing.push(format!("{STORYJSON_SUPPLEMENT} is unreadable"));
                return Ok(missing);
            }
        };
        let events = match supplement.get("events").and_then(|v| v.as_array()) {
            Some(events) => events,
            None => {
                missing.push(format!(
                    "{STORYJSON_SUPPLEMENT} is unreadable: events is not a list"
                ));
                return Ok(missing);
            }
        };
        for event in events {
            let Some(chapters) = event.get("chapters").and_then(|v| v.as_array()) else {
                continue;
            };
            for chapter in chapters {
                if let Some(key) = chapter.get("key").and_then(|v| v.as_str()) {
                    if !key.is_empty() {
                        story_paths.insert(story_path(key));
                    }
                }
            }
        }
    }

    missing.extend(
        story_paths
            .into_iter()
            .filter(|path| !names.contains(path))
            .collect::<Vec<_>>(),
    );
    Ok(missing)
}
