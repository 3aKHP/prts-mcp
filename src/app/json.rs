//! Legacy JSON/ZIP resolution, isolated from SQLite initialization.
use super::{path_token, DataView};
use crate::config::{BundleRoots, RuntimeConfig, REQUIRED_OPERATOR_FILES};
use crate::storage::generation::{
    activated_pair, activated_root, excel_path_of, extract_meta_path, gamedata_pair_path_for_read,
};
use crate::storage::ZipDirectoryBackend;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const REQUIRED_LEVELS_ENTRY: &str = "zh_CN/gamedata/levels/enemydata/enemy_database.json";

fn story_archive(path: &Path) -> Option<PathBuf> {
    (path.is_file()
        && !crate::storage::sqlite::is_database(path)
        && !crate::sync::release::has_pending_rollback(path))
    .then(|| path.to_owned())
}

fn open_bundle_zip(path: &Path, required: &[String]) -> Option<Arc<ZipDirectoryBackend>> {
    if !path.is_file() || crate::storage::sqlite::is_database(path) {
        return None;
    }
    let backend = ZipDirectoryBackend::open(path).ok()?;
    let refs: Vec<&str> = required.iter().map(String::as_str).collect();
    backend.has_all(&refs).then(|| Arc::new(backend))
}

fn required_excel_archive_entries() -> Vec<String> {
    REQUIRED_OPERATOR_FILES
        .iter()
        .map(|file| format!("zh_CN/gamedata/excel/{file}"))
        .collect()
}

/// TS `loadConfig`'s data-path half: pair pointer first, extract_meta
/// fallback, completeness gates. The bundled-data fallback joins in P7 with
/// the package layout.
pub(crate) fn resolve_view(config: &RuntimeConfig) -> DataView {
    resolve_view_with_legacy_story(config, Path::new("/data/storyjson/zh_CN.zip"))
}

fn resolve_view_with_legacy_story(config: &RuntimeConfig, legacy_story: &Path) -> DataView {
    let pair = activated_pair(&config.gamedata_path, &config.levels_path);
    let excel_active = pair
        .clone()
        .map(|(excel, _)| excel)
        .unwrap_or_else(|| activated_root(&config.gamedata_path));
    let excel_root = excel_path_of(&excel_active);
    // Check ownership after the files: custom writers publish their marker first.
    let excel_root = (crate::config::files_complete(&excel_root)
        && (config.is_custom_gamedata
            || crate::sync::source_guard::verify(&config.gamedata_path, &config.data_source)
                .is_ok()))
    .then_some(excel_root);

    let levels_active = pair
        .map(|(_, levels)| levels)
        .unwrap_or_else(|| activated_root(&config.levels_path));
    let levels_root = (crate::config::levels_complete(&levels_active)
        && (config.is_custom_gamedata
            || crate::sync::source_guard::verify(&config.levels_path, &config.data_source)
                .is_ok()))
    .then_some(levels_active);

    let story_zip = story_archive(&config.storyjson_zip)
        .filter(|_| {
            !config.story_sync_enabled
                || crate::sync::source_guard::verify(
                    config.storyjson_zip.parent().unwrap_or(Path::new(".")),
                    &config.data_source,
                )
                .is_ok()
        })
        .or_else(|| {
            if !config.data_source.is_default() {
                return None;
            }
            let archive = story_archive(legacy_story)?;
            // The legacy Docker cache may be outside the configured root. Its
            // own marker must be checked after resolving the file as well.
            crate::sync::source_guard::verify(
                legacy_story.parent().unwrap_or(Path::new(".")),
                &config.data_source,
            )
            .ok()?;
            Some(archive)
        });

    // Bundled read-only fallback (TS loadConfig's BUNDLED_*_PATH half):
    // only when the sync target is incomplete; prefer packaged ZIP archives
    // (`prts-mcp-bundle/v2`) and fall back to unpacked directory layouts for
    // backward compatibility with fixtures and existing directories.
    let bundles = config.bundle_root.as_deref().map(BundleRoots::of);
    let mut excel_zip = None;
    let excel_root = excel_root.or_else(|| {
        let roots = bundles.as_ref()?;
        if let Some(archive) = open_bundle_zip(&roots.excel_zip, &required_excel_archive_entries())
        {
            excel_zip = Some(archive);
            return Some(roots.excel_zip.clone());
        }
        let pair = activated_pair(&roots.gamedata, &roots.levels);
        let bundled_root = pair
            .clone()
            .map(|(excel, _)| excel)
            .unwrap_or_else(|| activated_root(&roots.gamedata));
        let bundled_excel = excel_path_of(&bundled_root);
        crate::config::files_complete(&bundled_excel).then_some(bundled_excel)
    });
    let mut levels_zip = None;
    let levels_root = levels_root.or_else(|| {
        let roots = bundles.as_ref()?;
        if let Some(archive) =
            open_bundle_zip(&roots.levels_zip, &[REQUIRED_LEVELS_ENTRY.to_string()])
        {
            levels_zip = Some(archive);
            return Some(roots.levels_zip.clone());
        }
        let pair = activated_pair(&roots.gamedata, &roots.levels);
        let bundled_root = pair
            .map(|(_, levels)| levels)
            .unwrap_or_else(|| activated_root(&roots.levels));
        crate::config::levels_complete(&bundled_root).then_some(bundled_root)
    });
    let story_zip = story_zip.or_else(|| {
        let roots = bundles.as_ref()?;
        story_archive(&roots.storyjson_zip)
    });

    DataView {
        excel_root,
        levels_root,
        story_zip,
        excel_zip,
        levels_zip,
        datasets: Arc::new(crate::domain::datasets::Datasets::new()),
        database: None,
    }
}

/// The signature covers the pair file, both extract_meta files, the story
/// archive and its rollback journal, and bundled archives.
pub(super) fn activation_signature(config: &RuntimeConfig) -> String {
    let pair = gamedata_pair_path_for_read(&config.gamedata_path, &config.levels_path);
    let mut signature = format!(
        "{};{};{};{};{}",
        path_token(&pair),
        path_token(&extract_meta_path(&config.gamedata_path)),
        path_token(&extract_meta_path(&config.levels_path)),
        path_token(&config.storyjson_zip),
        path_token(&crate::sync::release::rollback_journal_path(
            &config.storyjson_zip
        )),
    );
    if let Some(bundle_root) = &config.bundle_root {
        let roots = BundleRoots::of(bundle_root);
        signature.push(';');
        signature.push_str(&path_token(&roots.excel_zip));
        signature.push(';');
        signature.push_str(&path_token(&roots.levels_zip));
        signature.push(';');
        signature.push_str(&path_token(&roots.storyjson_zip));
    }
    signature
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::DataState;

    fn temp_root(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("prts-json-view-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &std::path::Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn config_for(root: &std::path::Path) -> RuntimeConfig {
        RuntimeConfig::from_lookup(|name| match name {
            "GAMEDATA_PATH" => Some(root.join("gamedata").to_string_lossy().into_owned()),
            "STORYJSON_PATH" => Some(root.join("nope.zip").to_string_lossy().into_owned()),
            _ => None,
        })
    }

    #[test]
    fn default_fallback_serves_bundle_when_sync_root_belongs_to_another_source() {
        let root = temp_root("bundle-foreign-root");
        let mut config = config_for(&root);
        config.is_custom_gamedata = false;
        config.data_backend = crate::config::DataBackend::Sqlite;
        config.allow_json_fallback = true;
        config.bundle_root = Some(root.join("bundle"));
        let bundled = excel_path_of(&root.join("bundle/gamedata"));
        for name in [
            "character_table.json",
            "handbook_info_table.json",
            "charword_table.json",
            "story_review_table.json",
        ] {
            write(&config.excel_path.join(name), "{}");
            write(&bundled.join(name), "{}");
        }
        crate::sync::source_guard::ensure(
            &root.join("foreign"),
            &crate::config::DataSource::parse(Some("team/assets")).unwrap(),
        )
        .unwrap();
        std::fs::copy(
            root.join("foreign/.prts-data-source.json"),
            config.gamedata_path.join(".prts-data-source.json"),
        )
        .unwrap();
        let state = DataState::new(Arc::new(config));
        assert_eq!(state.snapshot().excel_root, Some(bundled.clone()));
        assert_eq!(state.snapshot().excel_root, Some(bundled));
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn custom_source_accepts_explicit_readonly_json_without_sync_markers() {
        let root = temp_root("custom-readonly");
        let mut config = config_for(&root);
        config.data_source = crate::config::DataSource::parse(Some("team/assets")).unwrap();
        for name in [
            "character_table.json",
            "handbook_info_table.json",
            "charword_table.json",
            "story_review_table.json",
        ] {
            write(&config.excel_path.join(name), "{}");
        }
        write(&config.storyjson_zip, "PK-manual");
        let view = resolve_view(&config);
        assert!(view.excel_root.is_some());
        assert_eq!(view.story_zip, Some(config.storyjson_zip.clone()));
        assert!(!config.gamedata_path.join(".prts-data-source.json").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn custom_source_skips_default_writable_story_cache_but_keeps_bundle_fallback() {
        let root = temp_root("custom-story-fallback");
        let legacy_story = root.join("default/storyjson/zh_CN.zip");
        let bundled_story = root.join("bundle/storyjson/zh_CN.zip");
        write(&legacy_story, "PK-default");
        write(&bundled_story, "PK-bundle");
        let mut config = config_for(&root);
        config.bundle_root = Some(root.join("bundle"));
        assert_eq!(
            resolve_view_with_legacy_story(&config, &legacy_story).story_zip,
            Some(legacy_story.clone())
        );
        config.data_source = crate::config::DataSource::parse(Some("team/assets")).unwrap();
        assert_eq!(
            resolve_view_with_legacy_story(&config, &legacy_story).story_zip,
            Some(bundled_story)
        );
        config.bundle_root = None;
        assert!(resolve_view_with_legacy_story(&config, &legacy_story)
            .story_zip
            .is_none());
        let foreign_legacy = root.join("foreign/storyjson/zh_CN.zip");
        crate::sync::source_guard::ensure(foreign_legacy.parent().unwrap(), &config.data_source)
            .unwrap();
        write(&foreign_legacy, "PK-foreign");
        config.data_source = Default::default();
        config.bundle_root = Some(root.join("bundle"));
        assert_eq!(
            resolve_view_with_legacy_story(&config, &foreign_legacy).story_zip,
            Some(root.join("bundle/storyjson/zh_CN.zip"))
        );
        config.bundle_root = None;
        assert!(resolve_view_with_legacy_story(&config, &foreign_legacy)
            .story_zip
            .is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn snapshot_tracks_activation_changes() {
        let root = temp_root("swap");
        let config = Arc::new(config_for(&root));
        let state = DataState::new(Arc::clone(&config));

        // Empty volume → no data, but the service still resolves.
        let view = state.snapshot();
        assert!(view.excel_root.is_none());
        assert!(view.levels_root.is_none());

        // Publish a generation via the pair pointer (TS-written format).
        let excel_gen = root.join("gamedata/.releases/g1");
        let levels_gen = root.join("gamedata-levels/.releases/g1");
        for (root_dir, file) in [
            (&excel_gen, "zh_CN/gamedata/excel/stage_table.json"),
            (
                &levels_gen,
                "zh_CN/gamedata/levels/enemydata/enemy_database.json",
            ),
        ] {
            write(&root_dir.join(file), "{}");
        }
        for file in [
            "character_table.json",
            "handbook_info_table.json",
            "charword_table.json",
            "story_review_table.json",
        ] {
            write(&excel_gen.join("zh_CN/gamedata/excel").join(file), "{}");
        }
        write(
            &root.join(".gamedata_pair.json"),
            r#"{"commit_sha":"sha1","excel_data_root":".releases/g1","levels_data_root":".releases/g1"}"#,
        );

        // Same signature → cached view; the cached snapshot stays None until
        // the pointer files change on disk (they just did).
        let view = state.snapshot();
        let expected_excel = excel_gen.join("zh_CN/gamedata/excel");
        assert_eq!(
            view.excel_root.as_deref(),
            Some(expected_excel.canonicalize().unwrap().as_path())
        );
        assert_eq!(
            view.levels_root.as_deref(),
            Some(levels_gen.canonicalize().unwrap().as_path())
        );

        // A second snapshot with unchanged pointers reuses the same Arc.
        assert!(Arc::ptr_eq(&state.snapshot(), &state.snapshot()));

        // Removing the pair pointer degrades to the extract_meta fallback.
        std::fs::remove_file(root.join(".gamedata_pair.json")).unwrap();
        write(
            &root.join("gamedata/archives/extract_meta.json"),
            r#"{"commit_sha":"sha1","data_root":".releases/g1"}"#,
        );
        let view = state.snapshot();
        assert!(view.excel_root.is_some());
        assert!(view.levels_root.is_none()); // levels still resolves via its own root (no meta) → legacy root, incomplete
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn story_zip_resolution_prefers_configured_path() {
        let root = temp_root("story");
        let zip = root.join("storyjson/zh_CN.zip");
        write(&zip, "PK");
        let config = RuntimeConfig::from_lookup(|name| match name {
            "GAMEDATA_PATH" => Some(root.join("gamedata").to_string_lossy().into_owned()),
            "STORYJSON_PATH" => Some(zip.to_string_lossy().into_owned()),
            _ => None,
        });
        let state = DataState::new(Arc::new(config));
        assert_eq!(state.snapshot().story_zip.as_deref(), Some(zip.as_path()));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn bundled_zip_archives_resolve_cache_handles_and_yield_to_user_directory() {
        use crate::storage::{write_zip_entries, JsonStore};

        let root = temp_root("bundle-zips");
        let bundle = root.join("bundle");
        let excel_zip = bundle.join("gamedata/zh_CN-excel.zip");
        let levels_zip = bundle.join("gamedata-levels/zh_CN-levels.zip");
        let story_zip = bundle.join("storyjson/zh_CN.zip");
        write_zip_entries(
            &excel_zip,
            &[
                (
                    "zh_CN/gamedata/excel/character_table.json",
                    r#"{"char_002_amiya":{"name":"内置阿米娅"}}"#.as_bytes(),
                ),
                ("zh_CN/gamedata/excel/handbook_info_table.json", b"{}"),
                ("zh_CN/gamedata/excel/charword_table.json", b"{}"),
                ("zh_CN/gamedata/excel/story_review_table.json", b"{}"),
            ],
        )
        .unwrap();
        write_zip_entries(
            &levels_zip,
            &[
                (
                    "zh_CN/gamedata/levels/enemydata/enemy_database.json",
                    br#"{"enemies":[]}"#,
                ),
                (
                    "zh_CN/gamedata/levels/obt/main/level_main_00-01.json",
                    br#"{"waves":[]}"#,
                ),
            ],
        )
        .unwrap();
        write_zip_entries(
            &story_zip,
            &[
                ("zh_CN/gamedata/excel/story_review_table.json", b"{}"),
                ("zh_CN/storyinfo.json", b"{}"),
            ],
        )
        .unwrap();

        let mut config = config_for(&root);
        config.bundle_root = Some(bundle.clone());
        let state = DataState::new(Arc::new(config.clone()));
        let view1 = state.snapshot();
        let view2 = state.snapshot();
        assert!(Arc::ptr_eq(&view1, &view2));
        assert_eq!(view1.excel_root.as_deref(), Some(excel_zip.as_path()));
        assert_eq!(view1.levels_root.as_deref(), Some(levels_zip.as_path()));
        assert_eq!(view1.story_zip.as_deref(), Some(story_zip.as_path()));
        assert!(view1.excel_zip.is_some());
        assert!(view1.levels_zip.is_some());
        assert_eq!(
            view1
                .excel_store()
                .unwrap()
                .read_json("character_table.json")
                .unwrap()["char_002_amiya"]["name"],
            "内置阿米娅"
        );
        assert!(view1
            .levels_store()
            .unwrap()
            .exists("obt/main/level_main_00-01.json")
            .unwrap());
        assert_eq!(
            view1
                .levels_store()
                .unwrap()
                .read_json("enemydata/enemy_database.json")
                .unwrap()["enemies"],
            serde_json::json!([])
        );

        // User directory data takes precedence over bundled ZIP archives.
        for (file, body) in [
            (
                "character_table.json",
                r#"{"char_002_amiya":{"name":"用户阿米娅"}}"#,
            ),
            ("handbook_info_table.json", "{}"),
            ("charword_table.json", "{}"),
            ("story_review_table.json", "{}"),
        ] {
            write(&config.excel_path.join(file), body);
        }
        state.invalidate();
        let overridden = state.snapshot();
        assert_eq!(
            overridden.excel_root.as_deref(),
            Some(config.excel_path.as_path())
        );
        assert!(overridden.excel_zip.is_none());
        assert_eq!(
            overridden
                .excel_store()
                .unwrap()
                .read_json("character_table.json")
                .unwrap()["char_002_amiya"]["name"],
            "用户阿米娅"
        );
        // Levels still falls back to bundled ZIP independently.
        assert_eq!(
            overridden.levels_root.as_deref(),
            Some(levels_zip.as_path())
        );
        assert!(overridden.levels_zip.is_some());

        // A SQLite file disguised as a bundled ZIP must be ignored.
        let fake_bundle = root.join("fake-bundle");
        let fake_excel = fake_bundle.join("gamedata/zh_CN-excel.zip");
        std::fs::create_dir_all(fake_excel.parent().unwrap()).unwrap();
        let _conn = rusqlite::Connection::open(&fake_excel).unwrap();
        let mut fake_cfg = config_for(&root.join("empty-user"));
        fake_cfg.bundle_root = Some(fake_bundle);
        assert!(resolve_view(&fake_cfg).excel_root.is_none());

        let _ = std::fs::remove_dir_all(&root);
    }
}
