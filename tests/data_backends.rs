//! Both backends expose the same tools and ignore the other backend's files.
#[path = "support/sqlite.rs"]
mod sqlite_fixture;
#[path = "support/story_filters.rs"]
mod story_filters;

use std::{path::Path, process::Command};

use prts_mcp_rust::{
    config::RuntimeConfig,
    tools::{AppHandle, DispatchResult, OutputChannel},
};
use serde_json::{json, Value};

fn copy_tree(source: &Path, target: &Path) {
    std::fs::create_dir_all(target).unwrap();
    for entry in std::fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target.join(entry.file_name()));
        } else {
            std::fs::copy(entry.path(), target.join(entry.file_name())).unwrap();
        }
    }
}

fn config(root: &Path, backend: &str) -> RuntimeConfig {
    RuntimeConfig::from_lookup(|key| match key {
        "PRTS_DATA_BACKEND" => Some(backend.into()),
        "GAMEDATA_PATH" => Some(root.to_string_lossy().into_owned()),
        "STORYJSON_PATH" => Some(
            root.join("storyjson/zh_CN.zip")
                .to_string_lossy()
                .into_owned(),
        ),
        _ => None,
    })
}

async fn calls(root: &Path, backend: &str) -> Vec<Value> {
    let app = AppHandle::from_config(&config(root, backend));
    let registry = prts_mcp_rust::tools::registry();
    let mut results = Vec::new();
    for (name, args) in [
        ("list_stages", json!({})),
        (
            "search",
            json!({"pattern":"阿米娅","scope":"operators","limit":2}),
        ),
        ("list_story_events", json!({})),
        (
            "search_stories",
            json!({"pattern":"阿米娅","max_results":2}),
        ),
    ] {
        let tool = registry.iter().find(|tool| tool.name == name).unwrap();
        match (tool.dispatch)(&app, &args).await {
            DispatchResult::Outcome(outcome) => results.push(outcome.render(OutputChannel::Both)),
            DispatchResult::RpcError(code, error) => panic!("{name}: {code}: {error}"),
        }
    }
    results
}

#[tokio::test]
async fn backend_outputs_match_and_unselected_files_are_not_required() {
    let root = std::env::temp_dir().join(format!("prts-dual-{}", uuid::Uuid::new_v4()));
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/native-smoke");
    copy_tree(&fixture.join("zh_CN"), &root.join("zh_CN"));
    copy_tree(&fixture.join("storyjson"), &root.join("storyjson"));
    sqlite_fixture::compile(&root);

    let expected = calls(&root, "json").await;
    assert_eq!(expected, calls(&root, "sqlite").await);
    // Even a valid database explicitly supplied as a story archive must not
    // route JSON-mode story tools through the SQLite adapter.
    let mut explicit_story_database = config(&root, "json");
    let database_path = root.join("database/zh_CN.sqlite");
    explicit_story_database.storyjson_zip = database_path.clone();
    explicit_story_database.bundle_root = None;
    let view = AppHandle::from_config(&explicit_story_database).snapshot();
    assert!(view.database.is_none());
    assert_ne!(view.story_zip.as_ref(), Some(&database_path));
    drop(view);

    // A database renamed as the bundled story ZIP is also excluded.
    let bundled_story = root.join("bundle/storyjson/zh_CN.zip");
    std::fs::create_dir_all(bundled_story.parent().unwrap()).unwrap();
    std::fs::copy(&database_path, &bundled_story).unwrap();
    explicit_story_database.storyjson_zip = root.join("absent.zip");
    explicit_story_database.bundle_root = Some(root.join("bundle"));
    let view = AppHandle::from_config(&explicit_story_database).snapshot();
    assert!(view.database.is_none());
    assert_ne!(view.story_zip.as_ref(), Some(&bundled_story));
    drop(view);

    // SQLite must work on a fresh data view with every raw input absent.
    std::fs::rename(root.join("zh_CN"), root.join("raw-hidden")).unwrap();
    std::fs::rename(root.join("storyjson"), root.join("story-hidden")).unwrap();
    assert_eq!(expected, calls(&root, "sqlite").await);

    std::fs::rename(root.join("raw-hidden"), root.join("zh_CN")).unwrap();
    std::fs::rename(root.join("story-hidden"), root.join("storyjson")).unwrap();
    // JSON must ignore even an invalid database and pointer in its sync directory.
    std::fs::write(root.join("database/zh_CN.sqlite"), b"invalid database").unwrap();
    std::fs::write(root.join("database/active"), b"invalid pointer").unwrap();
    assert_eq!(expected, calls(&root, "json").await);
    assert!(AppHandle::from_config(&config(&root, "sqlite"))
        .snapshot()
        .database
        .is_none());
    assert!(AppHandle::from_config(&config(&root, "json"))
        .snapshot()
        .database
        .is_none());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn invalid_backend_exits_before_starting_the_protocol_or_sync() {
    for value in ["db", "SQLITE", "unknown"] {
        let output = Command::new(env!("CARGO_BIN_EXE_prts-mcp"))
            .env_clear()
            .env("PRTS_TRANSPORT", "stdio")
            .env("PRTS_DATA_BACKEND", value)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr)
            .contains("PRTS_DATA_BACKEND must be json or sqlite"));
    }
}

#[tokio::test]
async fn invalid_database_is_rejected_and_previous_generation_is_selected() {
    use prts_mcp_rust::storage::{database::ActiveDatabase, sqlite::GameDb};
    use sha2::{Digest, Sha256};
    use std::io::{Seek, SeekFrom, Write};

    let root = std::env::temp_dir().join(format!("prts-schema-{}", uuid::Uuid::new_v4()));
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/native-smoke");
    copy_tree(&fixture.join("zh_CN"), &root.join("zh_CN"));
    copy_tree(&fixture.join("storyjson"), &root.join("storyjson"));
    sqlite_fixture::compile(&root);

    let database_dir = root.join("database");
    let expected = calls(&root, "sqlite").await;
    let healthy = database_dir.join("previous-fixture.sqlite");
    std::fs::rename(database_dir.join("zh_CN.sqlite"), &healthy).unwrap();
    let previous = ActiveDatabase {
        file_name: "previous-fixture.sqlite".into(),
        source_version: "fixture".into(),
        revision: 1,
        sha256: format!("{:x}", Sha256::digest(std::fs::read(&healthy).unwrap())),
    };
    std::fs::write(database_dir.join("previous"), previous.encode().unwrap()).unwrap();
    for (index, (corruption, sql)) in [
        ("missing names", Some("DROP TABLE names")),
        ("missing story blocks", Some("DROP TABLE story_blocks")),
        (
            "missing name column",
            Some("ALTER TABLE names RENAME COLUMN name TO missing_name"),
        ),
        ("corrupt names page", None),
    ]
    .into_iter()
    .enumerate()
    {
        let mut active = previous.clone();
        active.file_name = format!("broken-{index}.sqlite");
        let broken = active.path(&database_dir);
        std::fs::copy(&healthy, &broken).unwrap();
        let connection = rusqlite::Connection::open(&broken).unwrap();
        if let Some(sql) = sql {
            connection.execute_batch(sql).unwrap();
        } else {
            let root_page: i64 = connection
                .query_row(
                    "SELECT rootpage FROM sqlite_schema WHERE name='names'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            let page_size: i64 = connection
                .pragma_query_value(None, "page_size", |row| row.get(0))
                .unwrap();
            drop(connection);
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .open(&broken)
                .unwrap();
            file.seek(SeekFrom::Start(
                u64::try_from((root_page - 1) * page_size).unwrap(),
            ))
            .unwrap();
            file.write_all(&[0]).unwrap();
        }
        assert!(GameDb::open(&broken).is_err(), "{corruption}");

        let mut explicit = config(&root, "sqlite");
        explicit.custom_database = Some(broken);
        assert!(AppHandle::from_config(&explicit)
            .snapshot()
            .database
            .is_none());

        std::fs::write(database_dir.join("active"), active.encode().unwrap()).unwrap();
        assert_eq!(
            AppHandle::from_config(&config(&root, "sqlite"))
                .snapshot()
                .database
                .as_ref()
                .unwrap()
                .path,
            healthy,
            "{corruption}"
        );
        assert_eq!(expected, calls(&root, "sqlite").await, "{corruption}");
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn bundled_zip_archives_serve_readonly_fallback_and_respect_user_override() {
    struct TempGuard {
        root: std::path::PathBuf,
    }
    impl TempGuard {
        #[cfg(unix)]
        fn make_writable(dir: &Path) {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755));
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        Self::make_writable(&path);
                    } else {
                        let _ =
                            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644));
                    }
                }
            }
        }
    }
    impl Drop for TempGuard {
        fn drop(&mut self) {
            #[cfg(unix)]
            Self::make_writable(&self.root);
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn collect_entries(base: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                collect_entries(base, &path, out);
            } else {
                let rel = path
                    .strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((rel, std::fs::read(&path).unwrap()));
            }
        }
    }

    let guard = TempGuard {
        root: std::env::temp_dir().join(format!("prts-zip-bundle-{}", uuid::Uuid::new_v4())),
    };
    let root = guard.root.as_path();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/native-smoke");
    let bundle = root.join("bundle");
    let excel_zip = bundle.join("gamedata/zh_CN-excel.zip");
    let levels_zip = bundle.join("gamedata-levels/zh_CN-levels.zip");
    let story_zip = bundle.join("storyjson/zh_CN.zip");

    let mut excel_owned = Vec::new();
    collect_entries(
        &fixture,
        &fixture.join("zh_CN/gamedata/excel"),
        &mut excel_owned,
    );
    let excel_refs: Vec<(&str, &[u8])> = excel_owned
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_slice()))
        .collect();
    prts_mcp_rust::storage::write_zip_entries(&excel_zip, &excel_refs).unwrap();

    let mut levels_owned = Vec::new();
    collect_entries(
        &fixture,
        &fixture.join("zh_CN/gamedata/levels"),
        &mut levels_owned,
    );
    let levels_refs: Vec<(&str, &[u8])> = levels_owned
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_slice()))
        .collect();
    prts_mcp_rust::storage::write_zip_entries(&levels_zip, &levels_refs).unwrap();

    std::fs::create_dir_all(story_zip.parent().unwrap()).unwrap();
    std::fs::copy(fixture.join("storyjson/zh_CN.zip"), &story_zip).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for f in [&excel_zip, &levels_zip, &story_zip] {
            std::fs::set_permissions(f, std::fs::Permissions::from_mode(0o444)).unwrap();
        }
        for d in [
            bundle.join("gamedata"),
            bundle.join("gamedata-levels"),
            bundle.join("storyjson"),
            bundle.clone(),
        ] {
            std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o555)).unwrap();
        }
    }

    let expected = calls(&fixture, "json").await;
    let empty_user = root.join("empty-user");
    std::fs::create_dir_all(&empty_user).unwrap();

    // 1. Default SQLite preference falls back to read-only bundled ZIP archives.
    let mut default_cfg = RuntimeConfig::from_lookup(|key| match key {
        "XDG_DATA_HOME" | "LOCALAPPDATA" => Some(empty_user.to_string_lossy().into_owned()),
        _ => None,
    });
    default_cfg.bundle_root = Some(bundle.clone());
    async fn run_calls(
        cfg: &RuntimeConfig,
        registry: &[prts_mcp_rust::tools::ToolEntry],
    ) -> Vec<Value> {
        let app = AppHandle::from_config(cfg);
        let mut results = Vec::new();
        for (name, args) in [
            ("list_stages", json!({})),
            (
                "search",
                json!({"pattern":"阿米娅","scope":"operators","limit":2}),
            ),
            ("list_story_events", json!({})),
            (
                "search_stories",
                json!({"pattern":"阿米娅","max_results":2}),
            ),
        ] {
            let tool = registry.iter().find(|tool| tool.name == name).unwrap();
            match (tool.dispatch)(&app, &args).await {
                DispatchResult::Outcome(outcome) => {
                    results.push(outcome.render(OutputChannel::Both))
                }
                DispatchResult::RpcError(code, error) => panic!("{name}: {code}: {error}"),
            }
        }
        results
    }

    let registry = prts_mcp_rust::tools::registry();
    assert_eq!(expected, run_calls(&default_cfg, &registry).await);

    // 1b. Explicit PRTS_DATA_BACKEND=sqlite must strictly refuse bundled ZIP fallback.
    let mut strict_sqlite_cfg = RuntimeConfig::from_lookup(|key| match key {
        "PRTS_DATA_BACKEND" => Some("sqlite".into()),
        "XDG_DATA_HOME" | "LOCALAPPDATA" => Some(empty_user.to_string_lossy().into_owned()),
        _ => None,
    });
    strict_sqlite_cfg.bundle_root = Some(bundle.clone());
    let strict_view = AppHandle::from_config(&strict_sqlite_cfg).snapshot();
    assert_eq!(strict_view.effective_backend(), "unavailable");
    assert!(strict_view.excel_root.is_none());
    assert!(strict_view.levels_root.is_none());
    assert!(strict_view.story_zip.is_none());

    // 2. Explicit PRTS_DATA_BACKEND=json offline fallback also serves from bundled ZIPs,
    // including stage level queries through zh_CN-levels.zip.
    let mut json_cfg = RuntimeConfig::from_lookup(|key| match key {
        "PRTS_DATA_BACKEND" => Some("json".into()),
        "XDG_DATA_HOME" | "LOCALAPPDATA" => Some(empty_user.to_string_lossy().into_owned()),
        _ => None,
    });
    json_cfg.bundle_root = Some(bundle.clone());
    assert_eq!(expected, run_calls(&json_cfg, &registry).await);
    let json_app = AppHandle::from_config(&json_cfg);
    let stage_enemies = registry
        .iter()
        .find(|tool| tool.name == "get_stage_enemies")
        .unwrap();
    let expected_enemies = match (stage_enemies.dispatch)(
        &AppHandle::from_config(&config(&fixture, "json")),
        &json!({"stage_id": "0-1"}),
    )
    .await
    {
        DispatchResult::Outcome(outcome) => outcome.render(OutputChannel::Both),
        DispatchResult::RpcError(code, error) => {
            panic!("fixture get_stage_enemies: {code}: {error}")
        }
    };
    match (stage_enemies.dispatch)(&json_app, &json!({"stage_id": "0-1"})).await {
        DispatchResult::Outcome(outcome) => {
            let rendered = outcome.render(OutputChannel::Both);
            assert!(
                rendered.get("isError").and_then(Value::as_bool) != Some(true),
                "{rendered}"
            );
            assert_eq!(rendered, expected_enemies);
        }
        DispatchResult::RpcError(code, error) => panic!("get_stage_enemies: {code}: {error}"),
    }

    // 3. Complete user directory overrides bundled ZIP archives.
    let user_dir = root.join("user-override");
    copy_tree(&fixture.join("zh_CN"), &user_dir.join("zh_CN"));
    let table_path = user_dir.join("zh_CN/gamedata/excel/character_table.json");
    let mut table: Value = serde_json::from_slice(&std::fs::read(&table_path).unwrap()).unwrap();
    table["char_002_amiya"]["name"] = json!("用户覆盖阿米娅");
    std::fs::write(&table_path, serde_json::to_vec(&table).unwrap()).unwrap();
    let mut override_cfg = RuntimeConfig::from_lookup(|key| match key {
        "PRTS_DATA_BACKEND" => Some("json".into()),
        "GAMEDATA_PATH" => Some(user_dir.to_string_lossy().into_owned()),
        _ => None,
    });
    override_cfg.bundle_root = Some(bundle.clone());
    let override_app = AppHandle::from_config(&override_cfg);
    let op_tool = registry
        .iter()
        .find(|tool| tool.name == "get_operator_basic_info")
        .unwrap();
    match (op_tool.dispatch)(&override_app, &json!({"name": "用户覆盖阿米娅"})).await {
        DispatchResult::Outcome(outcome) => {
            assert!(outcome
                .render(OutputChannel::Content)
                .to_string()
                .contains("用户覆盖阿米娅"));
        }
        DispatchResult::RpcError(code, error) => panic!("override: {code}: {error}"),
    }

    // 4. Replacing zh_CN-excel.zip on disk refreshes the cached DataView via
    // activation_signature without calling invalidate(). On Windows an open
    // read-only archive handle blocks in-place rename over the same path.
    #[cfg(unix)]
    {
        TempGuard::make_writable(&bundle);
        let mut updated_excel_owned = excel_owned;
        for (name, bytes) in &mut updated_excel_owned {
            if name == "zh_CN/gamedata/excel/character_table.json" {
                let mut updated: Value = serde_json::from_slice(bytes).unwrap();
                updated["char_002_amiya"]["name"] = json!("热更新归档阿米娅-signature-refresh");
                *bytes = serde_json::to_vec(&updated).unwrap();
            }
        }
        let updated_refs: Vec<(&str, &[u8])> = updated_excel_owned
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_slice()))
            .collect();
        let staged_zip = bundle.join("gamedata").join("zh_CN-excel.zip.new");
        prts_mcp_rust::storage::write_zip_entries(&staged_zip, &updated_refs).unwrap();
        std::fs::rename(&staged_zip, &excel_zip).unwrap();
        match (op_tool.dispatch)(
            &json_app,
            &json!({"name": "热更新归档阿米娅-signature-refresh"}),
        )
        .await
        {
            DispatchResult::Outcome(outcome) => {
                assert!(outcome
                    .render(OutputChannel::Content)
                    .to_string()
                    .contains("热更新归档阿米娅-signature-refresh"));
            }
            DispatchResult::RpcError(code, error) => {
                panic!("signature refresh: {code}: {error}")
            }
        }
    }
    #[cfg(not(unix))]
    let _ = excel_owned;
}
