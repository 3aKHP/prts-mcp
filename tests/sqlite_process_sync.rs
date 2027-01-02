//! Process-level sync contract: missing data → background sync → readable
//! without restart, and stdio exit with pending retry timers (docs/05
//! "传输与调度" + docs/07 P2 完成条件).

#[path = "support/sqlite.rs"]
mod sqlite_fixture;

#[path = "support/process_sync.rs"]
mod harness;

use harness::{sha256_hex, VID};
use serde_json::json;

fn release_assets() -> Vec<(String, Vec<u8>)> {
    let temp = std::env::temp_dir().join(format!("prts-process-db-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&temp).unwrap();
    let descriptor = sqlite_fixture::compiler::compile(&sqlite_fixture::compiler::Options {
        input: Some(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(".runtime/fixtures/minimal-gamedata-v1"),
        ),
        output: temp.join("zh_CN.sqlite"),
        version: VID.into(),
        revision: 1,
        allow_incomplete: true,
        ..Default::default()
    })
    .unwrap();
    let payload = std::fs::read(temp.join("zh_CN.sqlite.gz")).unwrap();
    let manifest = json!({"contractVersion":"prts-mcp-data/v1","source":{"versionId":VID},
        "publicationRevision":1,"sqlite":descriptor,
        "assets":{"zh_CN.sqlite.gz":{"size":payload.len(),"sha256":sha256_hex(&payload)}}});
    std::fs::remove_dir_all(temp).unwrap();
    vec![
        ("manifest.json".into(), manifest.to_string().into_bytes()),
        ("zh_CN.sqlite.gz".into(), payload),
    ]
}

#[tokio::test]
async fn missing_data_background_sync_readable_without_restart() {
    let run = harness::activate("sqlite", release_assets()).await;
    let mirror = &run.mirror;
    let xdg = &run.volume.0;
    // Runtime writes only immutable SQLite files, their lease, and text pointers.
    let source_root = xdg.join(format!("prts-mcp/sources/{}", harness::SOURCE_REPO));
    let database = source_root.join("database");
    let pointer = prts_mcp_rust::storage::database::active(&database)
        .unwrap()
        .unwrap();
    assert_eq!(pointer.source_version, VID);
    assert!(pointer.path(&database).is_file());
    assert!(!source_root.join("gamedata/archives").exists());
    assert!(!source_root.join("storyjson/zh_CN.zip").exists());
    assert!(mirror.hits() >= 4);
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
        .any(|path| path.ends_with(".sqlite.gz")));
    assert!(!mirror
        .requests
        .lock()
        .unwrap()
        .iter()
        .any(|path| path.ends_with(".zip")));
}

#[test]
fn stdio_exit_with_pending_retries() {
    harness::assert_stdio_exit("sqlite", "database sync will retry in 30s");
}
