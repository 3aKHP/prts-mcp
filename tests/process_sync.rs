//! Process-level sync contract: missing data → background sync → readable
//! without restart, and stdio exit with pending retry timers (docs/05
//! "传输与调度" + docs/07 P2 完成条件).

#[path = "support/process_sync.rs"]
mod harness;

use harness::{sha256_hex, VID};
use serde_json::{json, Value};
use std::{
    io::Write,
    time::{Duration, Instant},
};

/// Build the three release zips from the minimal fixture: stage/zone/item
/// tables are real, the remaining required entries are `{}` sentinels. The
/// resulting list_stages output is byte-identical to the P1 golden recorded
/// against the fixture (same tables, default arguments).
fn release_assets() -> Vec<(String, Vec<u8>)> {
    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/.runtime/fixtures/minimal-gamedata-v1"
    );
    let read = |name: &str| {
        std::fs::read(format!("{fixture}/zh_CN/gamedata/excel/{name}"))
            .unwrap_or_else(|e| panic!("fixture file {name}: {e}"))
    };
    let excel_entries: Vec<(String, Vec<u8>)> = [
        "character_table.json",
        "handbook_info_table.json",
        "charword_table.json",
        "story_review_table.json",
        "enemy_handbook_table.json",
        "stage_table.json",
        "zone_table.json",
        "item_table.json",
        "building_data.json",
        "skin_table.json",
        "skill_table.json",
    ]
    .iter()
    .map(|name| {
        let bytes = match *name {
            "stage_table.json" | "zone_table.json" | "item_table.json" => read(name),
            _ => b"{}".to_vec(),
        };
        (format!("zh_CN/gamedata/excel/{name}"), bytes)
    })
    .collect();
    let refs: Vec<(&str, &[u8])> = excel_entries
        .iter()
        .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
        .collect();
    let mut excel = Vec::new();
    {
        let mut cursor = std::io::Cursor::new(&mut excel);
        let mut zip = zip::ZipWriter::new(&mut cursor);
        let options: zip::write::SimpleFileOptions = zip::write::FileOptions::default();
        for (name, bytes) in &refs {
            zip.start_file(*name, options).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }
    let mut levels = Vec::new();
    {
        let mut cursor = std::io::Cursor::new(&mut levels);
        let mut zip = zip::ZipWriter::new(&mut cursor);
        let options: zip::write::SimpleFileOptions = zip::write::FileOptions::default();
        zip.start_file(
            "zh_CN/gamedata/levels/enemydata/enemy_database.json",
            options,
        )
        .unwrap();
        zip.write_all(b"{}").unwrap();
        zip.finish().unwrap();
    }
    let mut story = Vec::new();
    {
        let mut cursor = std::io::Cursor::new(&mut story);
        let mut zip = zip::ZipWriter::new(&mut cursor);
        let options: zip::write::SimpleFileOptions = zip::write::FileOptions::default();
        zip.start_file("zh_CN/gamedata/excel/story_review_table.json", options)
            .unwrap();
        zip.write_all(b"{}").unwrap();
        zip.start_file("zh_CN/storyinfo.json", options).unwrap();
        zip.write_all(b"{}").unwrap();
        zip.finish().unwrap();
    }
    let mut assets = vec![
        ("zh_CN-excel.zip".to_string(), excel),
        ("zh_CN-levels.zip".to_string(), levels),
        ("zh_CN.zip".to_string(), story),
    ];
    let entries: serde_json::Map<String, Value> = assets
        .iter()
        .map(|(name, bytes)| {
            (
                name.clone(),
                json!({"size":bytes.len(),"sha256":sha256_hex(bytes)}),
            )
        })
        .collect();
    let manifest =
        json!({"contractVersion":"prts-mcp-data/v1","source":{"versionId":VID},"assets":entries});
    assets.push(("manifest.json".into(), manifest.to_string().into_bytes()));
    assets
}

#[tokio::test]
async fn missing_data_background_sync_readable_without_restart() {
    let run = harness::activate("json", release_assets()).await;
    let mirror = &run.mirror;
    let xdg = &run.volume.0;
    // Volume state: pair published at the release generation, both datasets
    // same commit, story pack swapped in (isolated under signed custom source).
    let source_root = xdg.join(format!("prts-mcp/sources/{}", harness::SOURCE_REPO));
    let gamedata = source_root.join("gamedata");
    let pair_path = source_root.join(".gamedata_pair.json");
    // A tool may read the activated excel archive before the startup task
    // finishes publishing the pair and story. Wait for the state this next
    // assertion actually examines; first readable data is not sync completion.
    let deadline = Instant::now() + Duration::from_secs(90);
    while !pair_path.is_file()
        || !gamedata.join("archives/release_meta.json").is_file()
        || !source_root.join("storyjson/zh_CN.zip").is_file()
    {
        assert!(
            Instant::now() < deadline,
            "sync served data but did not finish volume publication"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let pair: Value = serde_json::from_str(&std::fs::read_to_string(pair_path).unwrap()).unwrap();
    assert_eq!(pair["commit_sha"], VID);
    let excel_root = gamedata.join(pair["excel_data_root"].as_str().unwrap());
    let levels_root = source_root
        .join("gamedata-levels")
        .join(pair["levels_data_root"].as_str().unwrap());
    assert!(excel_root
        .join("zh_CN/gamedata/excel/stage_table.json")
        .is_file());
    assert!(levels_root
        .join("zh_CN/gamedata/levels/enemydata/enemy_database.json")
        .is_file());
    let release_meta: Value = serde_json::from_str(
        &std::fs::read_to_string(gamedata.join("archives/release_meta.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(release_meta["commit_sha"], VID);
    assert!(source_root.join("storyjson/zh_CN.zip").is_file());
    // The mirror actually served the release (API + manifest + sig + assets).
    assert!(mirror.hits() >= 6);
    assert!(mirror
        .requests
        .lock()
        .unwrap()
        .iter()
        .any(|path| path.ends_with("manifest.json.sig")));
    assert!(mirror
        .requests
        .lock()
        .unwrap()
        .iter()
        .any(|path| path.ends_with("zh_CN-excel.zip")));
    assert!(!mirror
        .requests
        .lock()
        .unwrap()
        .iter()
        .any(|path| path.ends_with(".sqlite.gz")));
    assert!(!source_root.join("database").exists());
}

#[test]
fn stdio_exit_with_pending_retries() {
    harness::assert_stdio_exit("json", "sync will retry in 30s");
}
