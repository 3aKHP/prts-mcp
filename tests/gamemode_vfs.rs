//! Exercise the published gamemode tools against equivalent raw JSON and SQLite fixtures.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use flate2::{write::ZlibEncoder, Compression};
use prts_mcp_rust::{
    config::RuntimeConfig,
    domain::story::reader::story_zip_path,
    tools::{output::ToolOutcome, registry, AppHandle, DispatchResult, OutputChannel},
};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use zip::{write::SimpleFileOptions, ZipWriter};

const ROGUE_TABLE: &str = "roguelike_topic_table.json";
const ACTIVITY_TABLE: &str = "activity_table.json";
const STRONGHOLD_ARCHIVE: &str = "_akdp/stronghold_protocol.json";
const CHARACTER_TABLE: &str = "character_table.json";
const STAGE_TABLE: &str = "stage_table.json";
const MIZUKI_ENDING: &str = "/integrated_strategies/rogue_2/ending/ro2_ending_1";
const AVG_ID: &str = "Obt/Roguelike/RO2/level_rogue2_ending_1";
const PRESENT_NOTE: &str = "Obt/Rogue/rogue_2/Endbook/endbook_rogue_2_1_1";
const MISSING_NOTE: &str = "Obt/Rogue/rogue_2/Endbook/endbook_rogue_2_1_2";
const STORY: &str = r#"{"storyName":"测试剧情","storyList":[]}"#;
const BACKENDS: [&str; 2] = ["json", "sqlite"];

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new(excel: &[(&str, &str)], stories: &[(&str, &str)]) -> Self {
        let fixture = Self {
            root: std::env::temp_dir().join(format!("prts-modes-{}", uuid::Uuid::new_v4())),
        };
        fs::create_dir_all(fixture.excel_dir()).unwrap();
        // The JSON snapshot resolver checks these files before exposing Excel.
        for name in [
            CHARACTER_TABLE,
            "handbook_info_table.json",
            "charword_table.json",
            "story_review_table.json",
        ] {
            fs::write(fixture.excel_dir().join(name), "{}").unwrap();
        }
        for (name, contents) in excel {
            let target = fixture.excel_dir().join(name);
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::write(target, contents).unwrap();
        }
        if !stories.is_empty() {
            let mut zip = ZipWriter::new(File::create(fixture.story_zip()).unwrap());
            for (id, contents) in stories {
                zip.start_file(story_zip_path(id), SimpleFileOptions::default())
                    .unwrap();
                zip.write_all(contents.as_bytes()).unwrap();
            }
            zip.finish().unwrap();
        }
        fixture.write_database(excel, stories);
        fixture
    }

    fn excel_dir(&self) -> PathBuf {
        self.root.join("zh_CN/gamedata/excel")
    }

    fn story_zip(&self) -> PathBuf {
        self.root.join("story.zip")
    }

    fn write_database(&self, excel: &[(&str, &str)], stories: &[(&str, &str)]) {
        let db = Connection::open(self.root.join("data.sqlite")).unwrap();
        db.execute_batch(include_str!("../contracts/sqlite-schema-v1.sql"))
            .unwrap();
        db.execute_batch(
            "INSERT INTO meta VALUES ('sources_complete','1'),('derived_complete','1'),
             ('contract','prts-mcp-sqlite/v1'),('index_version','1'),
             ('language','zh_CN'),('excel_available','1')",
        )
        .unwrap();
        if !stories.is_empty() {
            db.execute("INSERT INTO meta VALUES ('story_available','1')", [])
                .unwrap();
        }
        for (path, contents) in excel {
            insert_source(&db, "excel", path, contents);
            if *path == CHARACTER_TABLE {
                // Basic-info dispatch uses the derived name and entity indexes.
                let characters: Value = serde_json::from_str(contents).unwrap();
                for (ordinal, (id, data)) in characters.as_object().unwrap().iter().enumerate() {
                    let ordinal = ordinal as i64;
                    if let Some(name) = data["name"].as_str().filter(|_| id.starts_with("char_")) {
                        db.execute(
                            "INSERT INTO names VALUES ('character_table',?,?,?)
                             ON CONFLICT(dataset,name) DO UPDATE SET key=excluded.key",
                            params![name, id, ordinal],
                        )
                        .unwrap();
                    }
                    db.execute(
                        "INSERT INTO entities VALUES ('character_table','',?,?,?,NULL)",
                        params![id, ordinal, data.to_string()],
                    )
                    .unwrap();
                }
            }
        }
        for (id, contents) in stories {
            insert_source(&db, "story", &story_zip_path(id), contents);
        }
        // A derived modes scope would return this stale result if used.
        db.execute_batch(
            "INSERT INTO searches VALUES ('modes',0,'残破合影','{}');
             INSERT INTO search_blocks VALUES ('modes',0,0,0,CAST('残破合影' AS BLOB));",
        )
        .unwrap();
    }

    fn apps_with_bundle(&self) -> impl Iterator<Item = AppHandle> + '_ {
        BACKENDS
            .into_iter()
            .map(|backend| self.app(backend))
            .chain(std::iter::once_with(|| self.bundled_app()))
    }

    fn bundled_app(&self) -> AppHandle {
        let bundle = self.root.join("bundle");
        let archive = bundle.join("gamedata/zh_CN-excel.zip");
        fs::create_dir_all(archive.parent().unwrap()).unwrap();
        let mut zip = ZipWriter::new(File::create(&archive).unwrap());
        let mut dirs = vec![self.excel_dir()];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else {
                    zip.start_file_from_path(
                        path.strip_prefix(&self.root).unwrap(),
                        SimpleFileOptions::default(),
                    )
                    .unwrap();
                    zip.write_all(&fs::read(path).unwrap()).unwrap();
                }
            }
        }
        zip.finish().unwrap();

        let mut config = RuntimeConfig::from_lookup(|key| match key {
            "PRTS_DATA_BACKEND" => Some("json".into()),
            "GAMEDATA_PATH" => Some(self.root.join("absent").to_string_lossy().into_owned()),
            _ => None,
        });
        config.bundle_root = Some(bundle);
        let app = AppHandle::from_config(&config);
        assert_eq!(app.snapshot().excel_root.as_ref(), Some(&archive));
        app
    }

    fn app(&self, backend: &str) -> AppHandle {
        let path = |path: &Path| Some(path.to_string_lossy().into_owned());
        let app = AppHandle::from_config(&RuntimeConfig::from_lookup(|key| match key {
            "PRTS_DATA_BACKEND" => Some(backend.into()),
            // SQLite tools must work without access to the raw fixture files.
            "PRTS_DATA_DB" if backend == "sqlite" => path(&self.root.join("data.sqlite")),
            "GAMEDATA_PATH" if backend == "sqlite" => path(&self.root.join("absent")),
            "STORYJSON_PATH" if backend == "sqlite" => path(&self.root.join("absent.zip")),
            "GAMEDATA_PATH" => path(&self.root),
            "STORYJSON_PATH" => path(&self.story_zip()),
            _ => None,
        }));
        assert_eq!(app.snapshot().effective_backend(), backend);
        app
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn insert_source(db: &Connection, namespace: &str, path: &str, contents: &str) {
    let bytes = contents.as_bytes();
    let mut compressed = ZlibEncoder::new(Vec::new(), Compression::default());
    compressed.write_all(bytes).unwrap();
    let sha = format!("{:x}", Sha256::digest(bytes));
    db.execute(
        "INSERT OR IGNORE INTO source_blobs VALUES (?,?,?)",
        params![sha, bytes.len() as i64, compressed.finish().unwrap()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO sources VALUES (?,?,?)",
        params![namespace, path, sha],
    )
    .unwrap();
}

fn relic(id: &str, name: &str, usage: &str) -> Value {
    json!({"id": id, "type": "RELIC", "name": name, "rarity": "NORMAL", "subType": "NONE",
        "usage": usage, "description": "藏品描述", "unlockCondDesc": "藏品解锁条件"})
}

fn roguelike() -> Value {
    let mut table = json!({"topics": {}, "details": {}, "modules": {"IGNORED": {}}});
    for (id, name, modules) in [
        (
            "rogue_6",
            "黑流树海",
            json!(["GRID_ZONE", "WEATHER", "SCRAP"]),
        ),
        ("rogue_1", "傀影与猩红孤钻", json!({})),
        ("rogue_2", "水月与深蓝之树", json!(["SANCHECK", "DICE"])),
        (
            "rogue_3",
            "探索者的银凇止境",
            json!(["CHAOS", "TOTEMBUFF", "VISION"]),
        ),
        (
            "rogue_5",
            "界园志异",
            json!(["COPPER", "WRATH", "CANDLE", "SKY"]),
        ),
        ("rogue_4", "萨卡兹的无终奇语", json!(["FRAGMENT"])),
    ] {
        table["topics"][id] = json!({"name": name, "moduleTypes": modules});
        table["details"][id] = json!({"items": {}, "endings": {}, "stages": {"ignored": {}}});
    }
    let item1 = "rogue_1_relic_a05";
    let item2 = "rogue_2_relic_fight_4";
    table["details"]["rogue_1"]["items"][item1] = relic(item1, "残破合影", "攻击力 +10%");
    table["details"]["rogue_2"]["items"][item2] = relic(item2, "残破合影", "攻击力 +20%");
    let mut token = relic("token", "测试代币", "代币效果");
    token["type"] = json!("TOKEN");
    table["details"]["rogue_1"]["items"]["token"] = token;

    let sami = &mut table["details"]["rogue_3"];
    let mut variants = Vec::new();
    for (suffix, grade) in [("_b", 6), ("_c", 9), ("", 0), ("_a", 3)] {
        let id = format!("rogue_3_relic_legacy_16{suffix}");
        sami["items"][&id] = relic(&id, "地形图", &format!("难度 {grade} 效果"));
        variants.push(json!({"relicId": id, "equivalentGrade": grade}));
    }
    sami["difficultyUpgradeRelicGroups"] = json!({"grade_group": {"relicData": variants}});

    let mizuki = &mut table["details"]["rogue_2"];
    mizuki["endings"] = json!({"upstream_dict_key": {
        "id": "ro2_ending_1", "name": "平凡即是喜乐", "desc": "结局描述",
        "changeEndingDesc": "结局变化", "bossIconId": "boss_syrysn"
    }});
    mizuki["archiveComp"] = json!({"endbook": {"endbook": {"different_dict_key": {
        "endId": "endbook_rogue_2_1", "endingId": "ro2_ending_1", "title": "平凡即是喜乐",
        "hasAvg": true, "avgId": AVG_ID, "clientEndbookItemDatas": [
            {"endBookId": "note_1", "endbookName": "十字路口", "unlockDesc": "需要触发某个故事", "textId": PRESENT_NOTE},
            {"endBookId": "note_2", "endbookName": "窃取神迹", "unlockDesc": "见证3次结局", "textId": MISSING_NOTE},
            {"endBookId": "note_3", "endbookName": "空链接", "unlockDesc": "", "textId": " \t "}
        ]
    }}}});
    table
}

fn stronghold() -> Value {
    json!({
        "basicInfo": {
            "act1autochess": {"name": "卫戍协议:盟约"},
            "act2autochess": {"name": "卫戍协议:盟约"}
        },
        "activity": {
            "AUTOCHESS_VERIFY1": {"act1vautochess": "ignored"},
            "AUTOCHESS_SEASON": {
                "act2autochess": {
                    "stageDatasDict": {"act1autochess_m01": {"weight": 50, "mode": ["mode_training_1"]}},
                    "modeDataDict": {"mode_training_1": {"name":" <color=#FF0000>入门协议</color> "}}
                },
                "act1autochess": {
                    "stageDatasDict": {
                        "act1autochess_m02": {"weight": 15, "mode": ["mode_unlisted"]},
                        "act1autochess_m01": {"weight": 60, "mode": ["mode_training_1", "mode_unlisted"]}
                    },
                    "modeDataDict": {"mode_training_1": {"name":"入门协议"}}
                }
            }
        }
    })
}

fn full_fixture(stories: &[(&str, &str)]) -> Fixture {
    Fixture::new(
        &[
            (ROGUE_TABLE, &roguelike().to_string()),
            (ACTIVITY_TABLE, &stronghold().to_string()),
            (
                STAGE_TABLE,
                r#"{"stages":{"act1autochess_m01":{"name":"测试关卡","code":"AC-1"}}}"#,
            ),
        ],
        stories,
    )
}

async fn call(app: &AppHandle, name: &str, args: Value) -> Value {
    dispatch(app, name, args).await.render(OutputChannel::Both)
}

async fn dispatch(app: &AppHandle, name: &str, args: Value) -> ToolOutcome {
    let tool = registry()
        .into_iter()
        .find(|tool| tool.name == name)
        .unwrap();
    match (tool.dispatch)(app, &args).await {
        DispatchResult::Outcome(outcome) => outcome,
        DispatchResult::RpcError(code, error) => panic!("{name}: {code}: {error}"),
    }
}

fn content(result: &Value) -> &str {
    result["content"][0]["text"].as_str().unwrap()
}

fn structured(result: &Value) -> &Value {
    result
        .get("structuredContent")
        .unwrap_or_else(|| panic!("{}", content(result)))
}

fn assert_search_snippet(result: &Value, evidence: &[&str]) {
    let text = structured(result)["results"][0]["text"].as_str().unwrap();
    // The heading echoes the query, and the result bullet includes the path.
    let snippet = content(result)
        .lines()
        .skip(1)
        .find_map(|line| line.strip_prefix("  "))
        .expect("missing indented search snippet");
    assert_eq!(snippet, text);
    assert!(!text.contains('<'), "unexpected HTML in {text:?}");
    for expected in evidence {
        assert!(text.contains(expected), "missing {expected:?} in {text:?}");
    }
}

fn paths(results: &Value) -> Vec<&str> {
    results
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["path"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn browse_path_rules_pagination_and_round_trips() {
    let fixture = full_fixture(&[]);
    for backend in BACKENDS {
        let app = fixture.app(backend);
        assert!(app.snapshot().datasets.is_empty());
        let root = call(&app, "list_modes", json!({})).await;
        assert_eq!(
            structured(&root),
            &json!({
                "path":"/", "total":2, "offset":0, "limit":50, "has_more":false, "items":[
                    {"path":"/integrated_strategies", "type":"dir", "name":"集成战略", "count":6},
                    {"path":"/stronghold_protocol", "type":"dir", "name":"卫戍协议", "count":2}
                ]
            })
        );
        assert_eq!(app.snapshot().datasets.len(), 2);

        let first = call(&app, "list_modes", json!({"path": "", "limit": 1})).await;
        assert_eq!(structured(&first)["has_more"], true);
        assert!(content(&first).contains("offset=1"));
        assert_eq!(
            paths(&structured(&first)["items"]),
            ["/integrated_strategies"]
        );
        let second = call(
            &app,
            "list_modes",
            json!({"path": "/", "limit": 1, "offset": 1}),
        )
        .await;
        assert_eq!(structured(&second)["has_more"], false);
        assert_eq!(structured(&second)["total"], 2);
        assert_eq!(
            paths(&structured(&second)["items"]),
            ["/stronghold_protocol"]
        );
        let past_end = call(
            &app,
            "list_modes",
            json!({"offset": 9_007_199_254_740_991_u64}),
        )
        .await;
        assert_eq!(structured(&past_end)["items"], json!([]));
        assert_eq!(structured(&past_end)["has_more"], false);

        let themes = call(
            &app,
            "list_modes",
            json!({"path": "integrated_strategies/"}),
        )
        .await;
        let themes = structured(&themes);
        assert_eq!(themes["total"], 6);
        assert_eq!(
            paths(&themes["items"]),
            (1..=6)
                .map(|i| format!("/integrated_strategies/rogue_{i}"))
                .collect::<Vec<_>>()
        );
        assert_eq!(themes["items"][0]["subtitle"], "模块：无");
        assert_eq!(
            themes["items"][2]["subtitle"],
            "模块：CHAOS、TOTEMBUFF、VISION"
        );
        assert_eq!(
            themes["items"][5]["subtitle"],
            "模块：GRID_ZONE、WEATHER、SCRAP"
        );

        let categories = call(
            &app,
            "list_modes",
            json!({"path": "/integrated_strategies/rogue_1"}),
        )
        .await;
        assert_eq!(
            paths(&structured(&categories)["items"]),
            [
                "/integrated_strategies/rogue_1/ending",
                "/integrated_strategies/rogue_1/relic",
            ]
        );
        let relics = call(
            &app,
            "list_modes",
            json!({"path": "integrated_strategies/rogue_1/relic/"}),
        )
        .await;
        let relics = structured(&relics);
        assert_eq!(relics["path"], "/integrated_strategies/rogue_1/relic");
        assert_eq!(relics["total"], 1);
        assert_eq!(relics["items"][0]["type"], "entry");
        let path = &relics["items"][0]["path"];
        let entry = call(&app, "get_mode_entry", json!({"path": path})).await;
        assert_eq!(structured(&entry)["path"], *path);
        assert_eq!(structured(&entry)["name"], "残破合影");
        assert_eq!(structured(&entry)["rarity"], "NORMAL");
        assert_eq!(structured(&entry)["sub_type"], "NONE");
        assert_eq!(structured(&entry)["description"], "藏品描述");
        assert_eq!(structured(&entry)["unlock_cond_desc"], "藏品解锁条件");
        let entry_as_dir = call(&app, "list_modes", json!({"path": path})).await;
        assert!(content(&entry_as_dir).contains("请使用 get_mode_entry"));
        for dir in [
            "/",
            "/integrated_strategies",
            "/integrated_strategies/rogue_1/relic",
        ] {
            let dir_as_entry = call(&app, "get_mode_entry", json!({"path": dir})).await;
            assert!(content(&dir_as_entry).contains("请使用 list_modes"));
        }
        let invalid = format!("{}/extra", path.as_str().unwrap());
        assert!(
            content(&call(&app, "get_mode_entry", json!({"path": invalid})).await)
                .contains("未找到")
        );
        for path in [
            "//",
            "/integrated_strategies//rogue_1",
            "/integrated_strategies/../rogue_1",
            "/./rogue_1",
            "a\\b",
            "a/\u{007f}",
        ] {
            for tool in ["list_modes", "get_mode_entry"] {
                assert!(
                    content(&call(&app, tool, json!({"path":path})).await).contains("玩法路径无效"),
                    "{path:?}"
                );
            }
        }
        for args in [
            json!({"limit":0}),
            json!({"limit":201}),
            json!({"offset":-1}),
            json!({"path":null}),
        ] {
            assert_eq!(call(&app, "list_modes", args).await["isError"], true);
        }
        assert_eq!(
            call(&app, "get_mode_entry", json!({})).await["isError"],
            true
        );

        let old = app.snapshot();
        app.data.invalidate();
        assert!(app.snapshot().datasets.is_empty());
        assert_eq!(old.datasets.len(), 2);
    }
}

#[tokio::test]
async fn aliases_disambiguate_and_search_paths_round_trip() {
    let fixture = full_fixture(&[]);
    for backend in BACKENDS {
        let app = fixture.app(backend);
        let shared = call(
            &app,
            "search",
            json!({"scope":"modes","pattern":"残破合影"}),
        )
        .await;
        assert_eq!(structured(&shared)["total"], 2);
        for (pattern, topic, id, usage) in [
            (
                "傀影.*残破合影",
                "傀影与猩红孤钻",
                "rogue_1_relic_a05",
                "攻击力 +10%",
            ),
            (
                "残破合影.*水月",
                "水月与深蓝之树",
                "rogue_2_relic_fight_4",
                "攻击力 +20%",
            ),
        ] {
            let hit = call(&app, "search", json!({"scope":"modes","pattern":pattern})).await;
            assert_eq!(structured(&hit)["total"], 1);
            let hit = &structured(&hit)["results"][0];
            assert_eq!(hit["topic"], topic);
            assert_eq!(hit["type"], "entry");
            assert_eq!(hit["category"], "relic");
            assert_eq!(hit["text"], usage);
            let entry = call(&app, "get_mode_entry", json!({"path":hit["path"]})).await;
            assert_eq!(structured(&entry)["id"], id);
            assert_eq!(structured(&entry)["usage"], usage);
            assert_eq!(structured(&entry)["path"], hit["path"]);
        }
    }
}

#[tokio::test]
async fn sami_relic_variants_are_ordered_and_link_to_each_member() {
    let fixture = full_fixture(&[]);
    for backend in BACKENDS {
        let app = fixture.app(backend);
        let search = call(
            &app,
            "search",
            json!({"scope":"modes","pattern":"IS#3.*地形图"}),
        )
        .await;
        assert_eq!(structured(&search)["total"], 4);
        let base = &structured(&search)["results"][0]["path"];
        assert_eq!(
            base,
            "/integrated_strategies/rogue_3/relic/rogue_3_relic_legacy_16"
        );
        let result = call(&app, "get_mode_entry", json!({"path":base})).await;
        let variants = structured(&result)["variants"].as_array().unwrap();
        assert!(content(&result).contains("强化变体"));
        for (variant, (suffix, grade)) in
            variants
                .iter()
                .zip([("", 0), ("_a", 3), ("_b", 6), ("_c", 9)])
        {
            assert_eq!(variant["id"], format!("rogue_3_relic_legacy_16{suffix}"));
            assert_eq!(variant["equivalent_grade"], grade);
            assert_eq!(variant["name"], "地形图");
            assert_eq!(variant["usage"], format!("难度 {grade} 效果"));
            assert_eq!(
                variant["path"],
                format!("{}{suffix}", base.as_str().unwrap())
            );
            let member = call(&app, "get_mode_entry", json!({"path":variant["path"]})).await;
            assert_eq!(structured(&member)["id"], variant["id"]);
            assert_eq!(structured(&member)["variants"], json!(variants));
        }
        assert_eq!(variants.len(), 4);
    }
}

#[tokio::test]
async fn mizuki_ending_joins_endbook_and_verifies_case_exact_stories() {
    let lower = AVG_ID.to_ascii_lowercase();
    let matching = full_fixture(&[(AVG_ID, STORY), (PRESENT_NOTE, STORY)]);
    let mismatched = full_fixture(&[(&lower, STORY)]);
    let unavailable = full_fixture(&[]);
    for backend in BACKENDS {
        for (fixture, verified) in [
            (&matching, true),
            (&mismatched, false),
            (&unavailable, false),
        ] {
            let app = fixture.app(backend);
            let search = call(
                &app,
                "search",
                json!({"scope":"modes","pattern":"水月.*平凡即是喜乐"}),
            )
            .await;
            assert_eq!(paths(&structured(&search)["results"]), [MIZUKI_ENDING]);
            let result = call(&app, "get_mode_entry", json!({"path":MIZUKI_ENDING})).await;
            assert!(content(&result).contains("见证3次结局"));
            let data = structured(&result);
            assert_eq!(data["name"], "平凡即是喜乐");
            assert_eq!(data["change_ending_desc"], "结局变化");
            assert_eq!(data["boss_icon_id"], "boss_syrysn");
            assert_eq!(data["endbook"]["end_id"], "endbook_rogue_2_1");
            assert_eq!(data["endbook"]["title"], "平凡即是喜乐");
            assert_eq!(data["endbook"]["has_avg"], true);
            assert_eq!(data["endbook"]["avg_id"], AVG_ID);
            assert_eq!(
                data["endbook"]["endbook_items"][0],
                json!({
                    "id":"note_1","name":"十字路口","unlock_desc":"需要触发某个故事","text_id":PRESENT_NOTE
                })
            );
            let links = data["links"].as_array().unwrap();
            assert_eq!(links.len(), 3);
            assert_eq!(links[0]["relation"], "ending_story");
            assert_eq!(links[0]["tier"], "direct");
            assert_eq!(links[0]["target_id"], AVG_ID);
            assert_eq!(links[1]["target_id"], PRESENT_NOTE);
            assert_eq!(
                links[2],
                json!({
                    "relation":"endbook_note","tier":"direct","target_id":MISSING_NOTE,"label":"窃取神迹"
                })
            );
            for (link, id) in [(&links[0], AVG_ID), (&links[1], PRESENT_NOTE)] {
                if verified {
                    assert_eq!(
                        link["target"],
                        json!({"tool":"read_story","args":{"story_key":id}})
                    );
                    let story = call(
                        &app,
                        link["target"]["tool"].as_str().unwrap(),
                        link["target"]["args"].clone(),
                    )
                    .await;
                    assert!(content(&story).contains("测试剧情"));
                } else {
                    assert!(link.get("target").is_none());
                }
            }
        }
    }
}

#[tokio::test]
async fn tactical_squads_join_band_refs_and_disambiguate_upgrades() {
    let mut source = roguelike();
    let sarkaz = &mut source["details"]["rogue_4"];
    sarkaz["items"] = json!({
        "first": {"id":"base","type":"BAND","name":"指挥分队","usage":"初始效果"},
        "second": {"id":"advanced","type":"BAND","name":"指挥分队","usage":"<b>强化效果</b>"},
        "third": {"id":"other","type":"BAND","name":"其他分队"},
        "fourth": {"id":"z_advanced","type":"BAND","name":"指挥分队"},
        "fifth": {"id":"a_further","type":"BAND","name":"指挥分队"}
    });
    sarkaz["bandRef"] = json!({
        "a": {"itemId":"a_further","normalBandId":"base","bandLevel":2},
        "b": {"itemId":"z_advanced","normalBandId":"base","bandLevel":1},
        "c": {"itemId":"base","normalBandId":"base","bandLevel":0},
        "d": {"itemId":"advanced","normalBandId":"base","bandLevel":1}
    });
    let fixture = Fixture::new(&[(ROGUE_TABLE, &source.to_string())], &[]);
    let path = "/integrated_strategies/rogue_4/squad";
    for backend in BACKENDS {
        let app = fixture.app(backend);
        let listing = call(&app, "list_modes", json!({"path":path})).await;
        let items = &structured(&listing)["items"];
        assert_eq!(items[0]["subtitle"], "萨卡兹的无终奇语 · Lv.2");
        assert_eq!(items[1]["subtitle"], "萨卡兹的无终奇语 · Lv.1");
        assert_eq!(items[1]["name"], "指挥分队");
        assert_eq!(items[2]["name"], "指挥分队");
        assert_eq!(items[2]["subtitle"], "萨卡兹的无终奇语");
        assert!(content(&listing).contains("萨卡兹的无终奇语 · Lv.1"));
        let search = call(
            &app,
            "search",
            json!({"scope":"modes","pattern":r"IS#4.*战术分队.*指挥分队 advanced Lv\.1 · 强化效果"}),
        )
        .await;
        let result = &structured(&search)["results"][0];
        assert_eq!(structured(&search)["total"], 1);
        assert_eq!(result["path"], items[1]["path"]);
        assert_eq!(result["name"], "指挥分队");
        assert_eq!(result["text"], "Lv.1 · 强化效果");

        let advanced = call(&app, "get_mode_entry", json!({"path":result["path"]})).await;
        let variants = structured(&advanced)["variants"].as_array().unwrap();
        assert_eq!(variants.len(), 4);
        for (variant, (id, level)) in variants.iter().zip([
            ("base", 0),
            ("advanced", 1),
            ("z_advanced", 1),
            ("a_further", 2),
        ]) {
            assert_eq!(variant["id"], id);
            assert_eq!(variant["band_level"], level);
            assert_eq!(variant["path"], format!("{path}/{id}"));
            let entry = call(&app, "get_mode_entry", json!({"path":variant["path"]})).await;
            assert_eq!(structured(&entry)["band_level"], level);
            assert_eq!(structured(&entry)["variants"], json!(variants));
        }
        let other = call(
            &app,
            "get_mode_entry",
            json!({"path":format!("{path}/other")}),
        )
        .await;
        assert_eq!(structured(&other)["band_level"], Value::Null);
        assert!(structured(&other).get("variants").is_none());
    }
}

#[tokio::test]
async fn monthly_squads_verify_operator_and_chat_targets() {
    const CHAT: &str = "Obt/Rogue/rogue_3/MonthRecord/month_record_rogue_3_1_1";
    const MISSING_CHAT: &str = "Obt/Rogue/rogue_3/MonthRecord/month_record_rogue_3_1_2";
    const PATH: &str = "/integrated_strategies/rogue_3/monthly_squad/month_team_1";
    let mut source = roguelike();
    let sami = &mut source["details"]["rogue_3"];
    // Reverse the two Amiyas here so only character-table order determines the winner.
    sami["monthSquad"] = json!({"key": {
        "id":"month_team_1","teamName":"探足","teamSubName":"雪原探索",
        "teamYear":"2023","teamMonth":"07","teamDes":"<b>踏足萨米</b>",
        "zoneId":"zone_1","chatId":"month_chat_rogue_3_1",
        "teamChars":[
            {"teamCharId":"char_248_mgllan"},{"teamCharId":"char_missing"},
            {"teamCharId":"char_unnamed"},{"teamCharId":"token_10001_test"},
            {"teamCharId":"char_1001_amiya2"},{"teamCharId":"char_002_amiya"}
        ]
    }});
    sami["archiveComp"]["chat"] = json!({"chat":{"month_chat_rogue_3_1":{"chatItemList":[
        {"floor":1,"chatZoneId":"zone_1","chatDesc":"<b>经年的雪</b>","chatStoryId":CHAT},
        {"floor":3,"chatZoneId":"zone_3","chatDesc":null,"chatStoryId":MISSING_CHAT},
        {"floor":5,"chatStoryId":""},
        {"floor":6,"chatStoryId":null}
    ]}}});
    let source = source.to_string();
    let fixture = Fixture::new(
        &[
            (ROGUE_TABLE, &source),
            (
                CHARACTER_TABLE,
                r#"{
                    "char_248_mgllan":{"name":"麦哲伦","displayNumber":"RL01"},
                    "char_002_amiya":{"name":"阿米娅","displayNumber":"R001"},
                    "char_1001_amiya2":{"name":"阿米娅","displayNumber":"R002"},
                    "char_unnamed":{"name":""},
                    "token_10001_test":{"name":"测试召唤物"}
                }"#,
            ),
        ],
        &[(CHAT, STORY), (&MISSING_CHAT.to_ascii_lowercase(), STORY)],
    );
    let without_data = Fixture::new(&[(ROGUE_TABLE, &source)], &[]);
    for backend in BACKENDS {
        let app = fixture.app(backend);
        for pattern in ["IS#3.*月度小队.*探足.*month_team_1 踏足萨米", "阿米娅"] {
            let search = call(&app, "search", json!({"scope":"modes","pattern":pattern})).await;
            assert_eq!(paths(&structured(&search)["results"]), [PATH]);
            assert_search_snippet(
                &search,
                &[
                    "踏足萨米",
                    "雪原探索",
                    "麦哲伦 (char_248_mgllan)",
                    "char_missing",
                    "阿米娅 (char_1001_amiya2)",
                    "阿米娅 (char_002_amiya)",
                ],
            );
        }
        let cached_datasets = app.snapshot().datasets.len();
        let result = call(&app, "get_mode_entry", json!({"path":PATH})).await;
        if backend == "sqlite" {
            assert_eq!(app.snapshot().datasets.len(), cached_datasets);
        }
        let entry = structured(&result);
        assert_eq!(entry["id"], "month_team_1");
        assert_eq!(entry["name"], "探足");
        assert_eq!(entry["sub_name"], "雪原探索");
        assert_eq!(entry["year"], "2023");
        assert_eq!(entry["month"], "07");
        assert_eq!(entry["description"], "<b>踏足萨米</b>");
        assert_eq!(entry["zone_id"], "zone_1");
        assert_eq!(entry["chat_id"], "month_chat_rogue_3_1");
        assert_eq!(
            entry["operators"],
            json!([
                "char_248_mgllan",
                "char_missing",
                "char_unnamed",
                "token_10001_test",
                "char_1001_amiya2",
                "char_002_amiya"
            ])
        );
        assert_eq!(entry["chats"].as_array().unwrap().len(), 4);
        assert_eq!(
            entry["chats"][0],
            json!({
                "floor":1,"chat_zone_id":"zone_1","chat_desc":"<b>经年的雪</b>","chat_story_id":CHAT
            })
        );
        assert!(!content(&result).contains("<b>"));
        let links = entry["links"].as_array().unwrap();
        assert_eq!(links.len(), 8);
        assert_eq!(
            links[0],
            json!({
                "relation":"squad_operator","tier":"direct","target_id":"char_248_mgllan","label":"麦哲伦",
                "target":{"tool":"get_operator_basic_info","args":{"name":"麦哲伦"}}
            })
        );
        for (link, id) in links[1..3].iter().zip(["char_missing", "char_unnamed"]) {
            assert_eq!(
                *link,
                json!({"relation":"squad_operator","tier":"direct","target_id":id})
            );
        }
        assert_eq!(
            links[3],
            json!({
                "relation":"squad_operator","tier":"direct","target_id":"token_10001_test","label":"测试召唤物"
            })
        );
        assert_eq!(
            links[4],
            json!({
                "relation":"squad_operator","tier":"direct","target_id":"char_1001_amiya2","label":"阿米娅",
                "target":{"tool":"get_operator_basic_info","args":{"name":"阿米娅"}}
            })
        );
        assert_eq!(
            links[5],
            json!({
                "relation":"squad_operator","tier":"direct","target_id":"char_002_amiya","label":"阿米娅"
            })
        );
        assert_eq!(
            links[6],
            json!({
                "relation":"monthly_squad_chat","tier":"direct","target_id":CHAT,"label":"第 1 层通讯",
                "target":{"tool":"read_story","args":{"story_key":CHAT}}
            })
        );
        assert_eq!(
            links[7],
            json!({
                "relation":"monthly_squad_chat","tier":"direct","target_id":MISSING_CHAT,"label":"第 3 层通讯"
            })
        );

        for (link, number) in [(&links[0], "RL01"), (&links[4], "R002")] {
            let target = &link["target"];
            let operator = call(
                &app,
                target["tool"].as_str().unwrap(),
                target["args"].clone(),
            )
            .await;
            assert_eq!(structured(&operator)["display_number"], number);
        }
        let story = call(&app, "read_story", links[6]["target"]["args"].clone()).await;
        assert!(content(&story).contains("测试剧情"));

        let unavailable = call(
            &without_data.app(backend),
            "get_mode_entry",
            json!({"path":PATH}),
        )
        .await;
        let fallback = structured(&unavailable)["links"].as_array().unwrap();
        assert_eq!(fallback.len(), links.len());
        for (link, expected) in fallback.iter().zip(links) {
            assert_eq!(link["target_id"], expected["target_id"]);
            assert!(link.get("target").is_none());
        }
    }
}

#[tokio::test]
async fn scenes_fall_back_to_id_and_sort_incoming_choices() {
    let mut source = roguelike();
    let sarkaz = &mut source["details"]["rogue_4"];
    sarkaz["choiceScenes"] = json!({
        "a":{"id":"scene_ro4_end3_enter","title":"","description":"<b>终末事件</b>"},
        "b":{"id":"null_title","title":null},
        "c":{"id":"missing_title"},
        "d":{"id":"titled","title":"遇见"}
    });
    sarkaz["choices"] = json!({
        "a":{"id":"choice_z","title":"离开","description":null,"nextSceneId":"scene_ro4_end3_enter"},
        "z":{"id":"choice_a","title":"接近","description":"<i>作出抉择</i>","nextSceneId":"scene_ro4_end3_enter"},
        "b":{"id":"choice_other","title":"经过","nextSceneId":"titled"},
        "c":{"id":"choice_terminal","title":"结束","nextSceneId":null}
    });
    let fixture = Fixture::new(&[(ROGUE_TABLE, &source.to_string())], &[]);
    let path = "/integrated_strategies/rogue_4/scene";
    for backend in BACKENDS {
        let app = fixture.app(backend);
        let listing = call(&app, "list_modes", json!({"path":path})).await;
        let items = structured(&listing)["items"].as_array().unwrap();
        assert_eq!(
            items
                .iter()
                .map(|item| item["name"].as_str().unwrap())
                .collect::<Vec<_>>(),
            [
                "missing_title",
                "null_title",
                "scene_ro4_end3_enter",
                "遇见"
            ]
        );
        let search = call(
            &app,
            "search",
            json!({"scope":"modes","pattern":"萨卡兹.*事件场景.*scene_ro4_end3_enter 终末事件"}),
        )
        .await;
        assert_eq!(
            paths(&structured(&search)["results"]),
            [format!("{path}/scene_ro4_end3_enter")]
        );
        assert_eq!(structured(&search)["results"][0]["text"], "终末事件");
        let result = call(&app, "get_mode_entry", json!({"path":items[2]["path"]})).await;
        assert_eq!(structured(&result)["id"], "scene_ro4_end3_enter");
        assert_eq!(structured(&result)["name"], "scene_ro4_end3_enter");
        assert_eq!(structured(&result)["title"], "");
        assert_eq!(structured(&result)["description"], "<b>终末事件</b>");
        assert_eq!(
            structured(&result)["incoming_choices"],
            json!([
                {"id":"choice_a","title":"接近","description":"<i>作出抉择</i>"},
                {"id":"choice_z","title":"离开","description":null}
            ])
        );
        assert!(content(&result).contains("接近 · `choice_a` · 作出抉择"));
        assert!(!content(&result).contains("<b>"));
        assert!(!content(&result).contains("<i>"));
        for item in &items[..2] {
            let empty = call(&app, "get_mode_entry", json!({"path":item["path"]})).await;
            assert_eq!(structured(&empty)["title"], Value::Null);
            assert_eq!(structured(&empty)["incoming_choices"], json!([]));
        }
    }
}

#[tokio::test]
async fn difficulties_use_canonical_mode_and_grade_ids() {
    let mut source = roguelike();
    source["details"]["rogue_1"]["difficulties"] = json!([
        {"modeDifficulty":"NORMAL","grade":0,"equivalentGrade":0,"name":"正式调查",
         "scoreFactor":1,"canUnlockItem":true,"ruleDesc":"普通规则"},
        {"modeDifficulty":"EASY","grade":0,"equivalentGrade":0,"name":"古堡观光",
         "subName":"推荐新手","scoreFactor":0.5,"canUnlockItem":false,"ruleDesc":"<b>简单规则</b>","addDesc":"补充规则"},
        {"modeDifficulty":"NORMAL","grade":15,"equivalentGrade":15,"name":"正式调查 15",
         "scoreFactor":2,"canUnlockItem":true,"ruleDesc":"高级规则"}
    ]);
    let fixture = Fixture::new(&[(ROGUE_TABLE, &source.to_string())], &[]);
    let path = "/integrated_strategies/rogue_1/difficulty";
    for backend in BACKENDS {
        let app = fixture.app(backend);
        let listing = call(&app, "list_modes", json!({"path":path})).await;
        assert_eq!(
            paths(&structured(&listing)["items"]),
            ["easy_0", "normal_0", "normal_15"].map(|id| format!("{path}/{id}"))
        );
        let search = call(
            &app,
            "search",
            json!({"scope":"modes","pattern":"IS#1.*难度等级.*古堡观光 easy_0 推荐新手 简单规则 补充规则"}),
        )
        .await;
        assert_eq!(
            paths(&structured(&search)["results"]),
            [format!("{path}/easy_0")]
        );
        let result = call(
            &app,
            "get_mode_entry",
            json!({"path":format!("{path}/easy_0")}),
        )
        .await;
        let entry = structured(&result);
        assert_eq!(entry["id"], "easy_0");
        assert_eq!(entry["mode_difficulty"], "EASY");
        assert_eq!(entry["grade"], 0);
        assert_eq!(entry["equivalent_grade"], 0);
        assert_eq!(entry["name"], "古堡观光");
        assert_eq!(entry["sub_name"], "推荐新手");
        assert_eq!(entry["score_factor"], 0.5);
        assert_eq!(entry["can_unlock_item"], false);
        assert_eq!(entry["rule_desc"], "<b>简单规则</b>");
        assert_eq!(entry["add_desc"], "补充规则");
        assert!(content(&result).contains("规则：简单规则"));
    }
}

#[tokio::test]
async fn item_categories_mount_conditionally_and_relics_join_archive() {
    let mut source = roguelike();
    source["details"]["rogue_1"]["archiveComp"]["relic"]["relic"] = json!({
        "other_key":{"relicId":"rogue_1_relic_a05","orderId":"001","isSpRelic":false},
        "not_an_item":{"orderId":"002","isSpRelic":true}
    });
    source["details"]["rogue_2"]["archiveComp"]["relic"]["relic"] = json!({
        "rogue_2_relic_fight_4":{"relicId":"","orderId":"002","isSpRelic":true}
    });
    let cases = [
        ("rogue_1", "CAPSULE", "play", "剧目", Some("Play"), "凯旋颂"),
        (
            "rogue_3",
            "EXPLORE_TOOL",
            "explore_tool",
            "探索道具",
            None,
            "密文板",
        ),
        (
            "rogue_6",
            "ACTIVE_TOOL",
            "support_item",
            "支援道具",
            Some("Support Item"),
            "便携补给",
        ),
    ];
    for (topic, kind, _, _, _, name) in cases {
        source["details"][topic]["items"]["test_item"] = json!({
            "id":"test_item","name":name,"type":kind,"rarity":"NORMAL","subType":"NONE",
            "usage":"<b>道具效果</b>","description":"道具描述","unlockCondDesc":"解锁条件"
        });
    }
    let fixture = Fixture::new(&[(ROGUE_TABLE, &source.to_string())], &[]);
    for backend in BACKENDS {
        let app = fixture.app(backend);
        for i in 1..=6 {
            let topic = format!("rogue_{i}");
            let path = format!("/integrated_strategies/{topic}");
            let listing = call(&app, "list_modes", json!({"path":path})).await;
            let items = structured(&listing)["items"].as_array().unwrap();
            assert_eq!(items.len(), if [1, 3, 6].contains(&i) { 3 } else { 2 });
            for (case_topic, _, category, label, subtitle, name) in cases {
                let dir_path = format!("{path}/{category}");
                let directory = items.iter().find(|item| item["path"] == dir_path);
                if case_topic != topic {
                    assert!(directory.is_none(), "{dir_path}");
                    continue;
                }
                let directory = directory.unwrap();
                assert_eq!(directory["name"], label);
                assert_eq!(directory["subtitle"].as_str(), subtitle);
                assert_eq!(directory["count"], 1);
                let search = call(
                    &app,
                    "search",
                    json!({"scope":"modes","pattern":format!("IS#{i}.*{label}.*{name} test_item 道具效果")}),
                )
                .await;
                let results = &structured(&search)["results"];
                assert_eq!(paths(results), [format!("{dir_path}/test_item")]);
                assert_eq!(results[0]["category"], category);
                let detail = call(&app, "get_mode_entry", json!({"path":results[0]["path"]})).await;
                let entry = structured(&detail);
                assert_eq!(entry["id"], "test_item");
                assert_eq!(entry["rarity"], "NORMAL");
                assert_eq!(entry["sub_type"], "NONE");
                assert_eq!(entry["usage"], "<b>道具效果</b>");
                assert_eq!(entry["description"], "道具描述");
                assert_eq!(entry["unlock_cond_desc"], "解锁条件");
                assert!(content(&detail).contains("效果：道具效果"));
            }
        }
        let relic = call(
            &app,
            "get_mode_entry",
            json!({
                "path":"/integrated_strategies/rogue_1/relic/rogue_1_relic_a05"
            }),
        )
        .await;
        assert_eq!(structured(&relic)["order_id"], "001");
        assert_eq!(structured(&relic)["is_sp_relic"], false);
        assert!(content(&relic).contains("藏品编号：001"));
        let fallback = call(
            &app,
            "get_mode_entry",
            json!({"path":"/integrated_strategies/rogue_2/relic/rogue_2_relic_fight_4"}),
        )
        .await;
        assert_eq!(structured(&fallback)["order_id"], "002");
        assert_eq!(structured(&fallback)["is_sp_relic"], true);
    }
}

#[tokio::test]
async fn roguelike_mount_accepts_null_collections_and_sparse_item_metadata() {
    let mut source = roguelike();
    let phantom = &mut source["details"]["rogue_1"];
    for field in [
        "difficultyUpgradeRelicGroups",
        "bandRef",
        "monthSquad",
        "choiceScenes",
        "choices",
        "difficulties",
    ] {
        phantom[field] = Value::Null;
    }
    phantom["archiveComp"] = json!({"relic":null,"chat":null});
    phantom["items"]["token"] = json!({"id":"token","name":"测试代币","type":"TOKEN"});
    phantom["items"]["null_token"] =
        json!({"id":"null_token","name":"测试代币","type":"TOKEN","rarity":null,"subType":null});
    let relic = &mut phantom["items"]["rogue_1_relic_a05"];
    relic.as_object_mut().unwrap().remove("rarity");
    relic["subType"] = Value::Null;
    source["details"]["rogue_2"]["archiveComp"]["endbook"]["endbook"]["different_dict_key"]
        ["clientEndbookItemDatas"] = Value::Null;
    source["details"]["rogue_3"]["archiveComp"] =
        json!({"chat":{"chat":null},"relic":{"relic":null}});
    source["details"]["rogue_4"]["archiveComp"] = Value::Null;
    let later_theme = &mut source["details"]["rogue_5"];
    later_theme["monthSquad"] = json!({"month_team_1":{
        "id":"month_team_1","teamName":"忆峥嵘","teamChars":null,"chatId":"month_chat_rogue_5_1"
    }});
    later_theme["archiveComp"]["chat"] =
        json!({"chat":{"month_chat_rogue_5_1":{"chatItemList":null}}});
    let fixture = Fixture::new(&[(ROGUE_TABLE, &source.to_string())], &[]);

    for backend in BACKENDS {
        let app = fixture.app(backend);
        let categories = call(
            &app,
            "list_modes",
            json!({"path":"/integrated_strategies/rogue_1"}),
        )
        .await;
        assert_eq!(
            paths(&structured(&categories)["items"]),
            [
                "/integrated_strategies/rogue_1/ending",
                "/integrated_strategies/rogue_1/relic"
            ]
        );
        let listing = call(
            &app,
            "list_modes",
            json!({"path":"/integrated_strategies/rogue_1/relic"}),
        )
        .await;
        let relic_path = "/integrated_strategies/rogue_1/relic/rogue_1_relic_a05";
        assert_eq!(paths(&structured(&listing)["items"]), [relic_path]);
        let entry = call(&app, "get_mode_entry", json!({"path":relic_path})).await;
        let data = structured(&entry);
        assert_eq!(data.get("rarity"), Some(&Value::Null));
        assert_eq!(data.get("sub_type"), Some(&Value::Null));
        assert!(data.get("variants").is_none());
        assert!(data.get("order_id").is_none());
        assert!(data.get("is_sp_relic").is_none());
        assert!(content(&entry).contains("攻击力 +10%"));
        assert!(!content(&entry).contains("稀有度："));
        assert!(!content(&entry).contains("子类型："));

        let ending = call(&app, "get_mode_entry", json!({"path":MIZUKI_ENDING})).await;
        assert_eq!(structured(&ending)["endbook"]["endbook_items"], json!([]));
        let monthly_squad = call(
            &app,
            "get_mode_entry",
            json!({"path":"/integrated_strategies/rogue_5/monthly_squad/month_team_1"}),
        )
        .await;
        let squad = structured(&monthly_squad);
        for collection in ["operators", "chats", "links"] {
            assert_eq!(squad[collection], json!([]));
        }
    }
}

#[tokio::test]
async fn ending_without_avg_omits_story_link_but_keeps_note_links() {
    let mut source = roguelike();
    let mizuki = &mut source["details"]["rogue_2"];
    mizuki["endings"]["upstream_dict_key"] = json!({"id":"ro2_ending_1","name":"平凡即是喜乐"});
    mizuki["archiveComp"]["endbook"]["endbook"]["different_dict_key"]["hasAvg"] = json!(false);
    let fixture = Fixture::new(
        &[(ROGUE_TABLE, &source.to_string())],
        &[(AVG_ID, STORY), (PRESENT_NOTE, STORY)],
    );

    for backend in BACKENDS {
        let app = fixture.app(backend);
        let ending = call(&app, "get_mode_entry", json!({"path":MIZUKI_ENDING})).await;
        let data = structured(&ending);
        assert_eq!(data["endbook"]["has_avg"], false);
        assert_eq!(data["endbook"]["avg_id"], AVG_ID);
        let links = data["links"].as_array().unwrap();
        assert_eq!(links.len(), 2);
        assert!(links.iter().all(|link| link["relation"] == "endbook_note"));
        assert_eq!(links[0]["target"]["tool"], "read_story");
        assert!(content(&ending).contains(" · 水月与深蓝之树\n\n## 结局手记 · 平凡即是喜乐"));
    }
}

#[tokio::test]
async fn stronghold_preserves_season_weights_and_verifies_stage_targets() {
    let fixture = full_fixture(&[]);
    for backend in BACKENDS {
        let app = fixture.app(backend);
        let seasons = call(&app, "list_modes", json!({"path":"/stronghold_protocol"})).await;
        assert_eq!(
            paths(&structured(&seasons)["items"]),
            [
                "/stronghold_protocol/act1autochess",
                "/stronghold_protocol/act2autochess"
            ]
        );
        let search = call(
            &app,
            "search",
            json!({"scope":"modes","pattern":"卫戍协议.*act1autochess_m01.*入门协议"}),
        )
        .await;
        let hits = structured(&search)["results"].as_array().unwrap();
        assert_eq!(hits.len(), 2);
        for (hit, (season, weight)) in hits
            .iter()
            .zip([("act1autochess", 60), ("act2autochess", 50)])
        {
            assert_eq!(hit["topic"], format!("卫戍协议:盟约 ({season})"));
            assert_eq!(
                hit["path"],
                format!("/stronghold_protocol/{season}/stages/act1autochess_m01")
            );
            let paths = call(
                &app,
                "list_modes",
                json!({"path": format!("/stronghold_protocol/{season}/stages")}),
            )
            .await;
            assert_eq!(structured(&paths)["items"][0]["path"], hit["path"]);
            let result = call(&app, "get_mode_entry", json!({"path":hit["path"]})).await;
            let data = structured(&result);
            assert_eq!(data["weight"], weight);
            assert_eq!(
                data["modes"][0],
                json!({"id":"mode_training_1","name":"入门协议"})
            );
            let link = &data["links"][0];
            assert_eq!(link["relation"], "base_stage");
            assert_eq!(link["tier"], "direct");
            assert_eq!(link["target_id"], "act1autochess_m01");
            assert_eq!(
                link["target"],
                json!({"tool":"get_stage_info","args":{"stage_id":"act1autochess_m01"}})
            );
            let base = call(
                &app,
                link["target"]["tool"].as_str().unwrap(),
                link["target"]["args"].clone(),
            )
            .await;
            assert_eq!(structured(&base)["name"], "测试关卡");
        }
        let missing = call(
            &app,
            "get_mode_entry",
            json!({"path":"/stronghold_protocol/act1autochess/stages/act1autochess_m02"}),
        )
        .await;
        assert_eq!(
            structured(&missing)["modes"],
            json!([{"id":"mode_unlisted"}])
        );
        assert!(structured(&missing)["links"][0].get("target").is_none());
        let excluded = call(
            &app,
            "list_modes",
            json!({"path":"/stronghold_protocol/act1vautochess"}),
        )
        .await;
        assert!(content(&excluded).contains("未找到玩法路径"));
    }
}

fn stronghold_categories() -> Value {
    let mut source = stronghold();
    let seasons = &mut source["activity"]["AUTOCHESS_SEASON"];
    let act1 = &mut seasons["act1autochess"];
    act1["bondInfoDict"] = json!({"yanShip": {
        "bondId":null, "name":"炎", "desc":"【炎】干员<@ba.vup>攻击力</>提升\n<在场<@autochess.dgreen>6</>名干员>生效",
        "activeCount":3, "activeCondition":"BOARD", "activeType":"BATTLE", "effectId":"bondeffect_yan", "weight":10
    }});
    act1["bandDataListDict"] = json!({
        "band_bldsk":{"bandId":null,"effectId":"strategy","bandDesc":"全队攻击力提升","sortId":1,"totalHp":27,"victorCount":3,
            "modeTypeList":["LOCAL","SINGLE"],"bandRewardModulus":1.25},
        "band_unnamed":{"effectId":"unnamed","modeTypeList":null}
    });
    act1["effectInfoDataDict"] = json!({
        "strategy":{"effectName":"重点监护", "effectType":"BAND_INITIAL", "effectCounterType":"NONE"},
        "equip":{"effectId":null,"effectName":"炎国匕首","effectDesc":"<b>攻击力</b>提升","continuedRound":-1,"enemyPrice":0},
        "unnamed":{"effectName":"  "}
    });
    act1["trapChessDataDict"] = json!({
        "equip_a":{"chessId":null,"isGolden":null,"effectId":"equip","giveBondId":"yanShip","purchasePrice":1,"upgradeChessId":"equip_b",
            "upgradeNum":2,"trapDuration":-1,"canGiveBond":false,"itemType":"EQUIP"},
        "equip_b":{"effectId":"equip","isGolden":true},
        "equip_missing":{"effectId":"missing"}
    });
    act1["charShopChessDatas"] = json!({
        "shop_a":{"charId":"char_test","goldenChessId":"shop_b","chessLevel":2,"chessType":"PRESET","isHidden":false},
        "shop_copy":{"charId":"char_test"},
        "shop_diy":{"charId":null},
        "shop_missing":{"charId":"char_missing"},
        "shop_token":{"charId":"token_test"}
    });
    act1["charChessDataDict"] = json!({
        "shop_a":{"bondIds":["yanShip"],"garrisonIds":["garrison_a"],"upgradeChessId":"shop_b","upgradeNum":3},
        "shop_b":{"garrisonIds":["garrison_a","garrison_b"]},
        "shop_copy":{"garrisonIds":["garrison_a"]},
        "shop_diy":{"bondIds":{},"garrisonIds":null},
        "shop_missing":{"garrisonIds":["garrison_a"]},
        "shop_token":{"garrisonIds":["garrison_a"]}
    });
    act1["garrisonDataDict"] = json!({
        "garrison_a":{"garrisonDesc":"<战斗中>使【炎】干员<@ba.vup>攻速</>提升","eventType":"IN_BATTLE",
            "eventTypeDesc":"作战能力","effectType":"GAIN_BUFF","charLevel":0},
        "garrison_b":{"description":"精锐驻防效果"}
    });
    act1["bossInfoDict"] = json!({"boss_1":{
        "bossId":null, "sortId":1, "weight":6, "bloodPoint":247500, "bloodPointNormal":675000,
        "bloodPointHard":1800000, "bloodPointAbyss":0, "isHidingBoss":false
    }});
    act1["modeDataDict"]["mode_training_1"] = json!({
        "modeId":null,"name":"入门协议","code":"AC-TR-1","sortId":1,"desc":"用以熟悉协议内容的模式",
        "effectDescList":["<@ba.vup>仅可使用预置干员</>"],"preposedMode":null,"unlockText":"完成教程",
        "modeType":"LOCAL","modeDifficulty":"TRAINING","activeBondIdList":["yanShip"]
    });
    let from_act1 = act1.clone();
    let act2 = &mut seasons["act2autochess"];
    for (key, value) in from_act1.as_object().unwrap() {
        if key != "stageDatasDict" {
            act2[key] = value.clone();
        }
    }
    act2["bondInfoDict"]["yanShip"]["desc"] = json!("【炎】干员的攻击范围扩大");
    act2["bandDataListDict"]["band_bldsk"]["totalHp"] = json!(28);
    act2["bossInfoDict"]["boss_1"]["bloodPointAbyss"] = json!(3600000);
    seasons["act1vautochess"] = json!({});
    source
}

async fn stronghold_entry(app: &AppHandle, season: &str, entry: &str) -> Value {
    call(
        app,
        "get_mode_entry",
        json!({"path": format!("/stronghold_protocol/{season}/{entry}")}),
    )
    .await
}

#[tokio::test]
async fn stronghold_lists_and_reads_all_categories_in_each_season() {
    let source = stronghold_categories().to_string();
    let fixture = Fixture::new(&[(ACTIVITY_TABLE, &source)], &[]);
    for backend in BACKENDS {
        let app = fixture.app(backend);
        for (season, hp, stages, abyss_hp) in [
            ("act1autochess", 27, 2, 0),
            ("act2autochess", 28, 1, 3600000),
        ] {
            let prefix = format!("/stronghold_protocol/{season}");
            let result = call(&app, "list_modes", json!({"path":prefix})).await;
            let dirs = structured(&result)["items"].as_array().unwrap();
            let expected = [
                ("bands", "策略", "Strategies", 2),
                ("bonds", "盟约", "Bonds", 1),
                ("bosses", "首领", "Bosses", 1),
                ("effects", "效果词条", "Effects", 3),
                ("garrisons", "驻防特质", "Garrisons", 2),
                ("modes", "子模式", "Modes", 1),
                ("operators", "调配干员", "Operators", 5),
                ("stages", "关卡", "Stages", stages),
                ("traps", "装备", "Equipment", 3),
            ];
            assert_eq!(dirs.len(), expected.len());
            for (dir, (category, name, english, count)) in dirs.iter().zip(expected) {
                assert_eq!(
                    dir,
                    &json!({"path":format!("{prefix}/{category}"),
                    "type":"dir", "name":name, "subtitle":english, "count":count})
                );
                let listing = call(&app, "list_modes", json!({"path":dir["path"]})).await;
                let entries = &structured(&listing)["items"];
                assert_eq!(entries.as_array().unwrap().len(), count);
                for path in paths(entries) {
                    let entry = call(&app, "get_mode_entry", json!({"path":path})).await;
                    assert_eq!(structured(&entry)["path"], path);
                }
            }

            let band = stronghold_entry(&app, season, "bands/band_bldsk").await;
            assert_eq!(structured(&band)["band_id"], "band_bldsk");
            assert_eq!(structured(&band)["name"], "重点监护");
            assert_eq!(structured(&band)["total_hp"], hp);
            assert_eq!(
                structured(&band)["mode_type_list"],
                json!(["LOCAL", "SINGLE"])
            );
            assert_eq!(structured(&band)["band_reward_modulus"], 1.25);
            let bond = stronghold_entry(&app, season, "bonds/yanShip").await;
            assert_eq!(structured(&bond)["bond_id"], "yanShip");
            let desc = if season == "act1autochess" {
                "【炎】干员攻击力提升\n〈在场6名干员〉生效"
            } else {
                "【炎】干员的攻击范围扩大"
            };
            assert_eq!(structured(&bond)["desc"], desc);
            assert!(content(&bond).contains(desc));
            assert_eq!(structured(&bond)["active_count"], 3);
            let boss = stronghold_entry(&app, season, "bosses/boss_1").await;
            assert_eq!(structured(&boss)["boss_id"], "boss_1");
            assert_eq!(structured(&boss)["blood_point_abyss"], abyss_hp);
            let mode = stronghold_entry(&app, season, "modes/mode_training_1").await;
            assert_eq!(structured(&mode)["mode_id"], "mode_training_1");
            assert_eq!(structured(&mode)["active_bond_id_list"], json!(["yanShip"]));
            assert_eq!(
                structured(&mode)["effect_desc_list"],
                json!(["仅可使用预置干员"])
            );
            let effect = stronghold_entry(&app, season, "effects/equip").await;
            assert_eq!(structured(&effect)["effect_id"], "equip");
            assert_eq!(structured(&effect)["effect_desc"], "攻击力提升");
            let equip = stronghold_entry(&app, season, "traps/equip_a").await;
            assert_eq!(structured(&equip)["chess_id"], "equip_a");
            assert_eq!(structured(&equip)["is_golden"], false);
            assert_eq!(structured(&equip)["effect_desc"], "攻击力提升");
            assert_eq!(structured(&equip)["bond_name"], "炎");
            for (path, name) in [
                ("traps/equip_a", "炎国匕首"),
                ("traps/equip_b", "炎国匕首（进阶）"),
                ("traps/equip_missing", "equip_missing"),
                ("effects/unnamed", "unnamed"),
                ("bands/band_unnamed", "band_unnamed"),
            ] {
                assert_eq!(
                    structured(&stronghold_entry(&app, season, path).await)["name"],
                    name
                );
            }
        }
        let root = call(&app, "list_modes", json!({"path":"/stronghold_protocol"})).await;
        assert_eq!(structured(&root)["total"], 2);
    }
}

#[tokio::test]
async fn stronghold_verifies_operator_and_garrison_links_and_search_round_trips() {
    let fixture = Fixture::new(
        &[
            (ACTIVITY_TABLE, &stronghold_categories().to_string()),
            (
                CHARACTER_TABLE,
                r#"{"char_test":{"name":"见行者","displayNumber":"LT01"},"token_test":{"name":"测试召唤物"}}"#,
            ),
        ],
        &[],
    );
    // Keep only SQLite's derived character entities and names. Raw table reads cannot supply these names.
    Connection::open(fixture.root.join("data.sqlite"))
        .unwrap()
        .execute(
            "DELETE FROM sources WHERE namespace='excel' AND path=?1",
            [CHARACTER_TABLE],
        )
        .unwrap();

    for backend in BACKENDS {
        let app = fixture.app(backend);
        let season = "act1autochess";
        let target = json!({"tool":"get_operator_basic_info","args":{"name":"见行者"}});
        let result = stronghold_entry(&app, season, "operators/shop_a").await;
        let operator = structured(&result);
        assert_eq!(operator["name"], "见行者");
        assert_eq!(operator["chess_level"], 2);
        assert_eq!(operator["bond_names"], json!(["炎"]));
        assert_eq!(
            operator["garrison_descriptions"],
            json!(["〈战斗中〉使【炎】干员攻速提升"])
        );
        assert_eq!(operator["golden_chess_id"], "shop_b");
        assert!(content(&result).contains("等阶 2"));
        assert_eq!(
            operator["links"][0],
            json!({
                "tier":"direct","relation":"operator","label":"见行者","target_id":"char_test","target":target
            })
        );
        let base = call(&app, "get_operator_basic_info", target["args"].clone()).await;
        assert_eq!(structured(&base)["name"], "见行者");

        let garrison = stronghold_entry(&app, season, "garrisons/garrison_a").await;
        let data = structured(&garrison);
        assert_eq!(data["name"], "作战能力 (garrison_a)");
        assert_eq!(
            data["char_ids"],
            json!(["char_missing", "char_test", "token_test"])
        );
        assert_eq!(data["links"][0]["target_id"], "char_missing");
        assert!(data["links"][0].get("target").is_none());
        assert_eq!(data["links"][1]["target"], target);
        assert_eq!(data["links"][2]["label"], "测试召唤物");
        assert!(data["links"][2].get("target").is_none());
        let elite = stronghold_entry(&app, season, "garrisons/garrison_b").await;
        assert_eq!(structured(&elite)["links"][0], operator["links"][0]);

        for (id, name, target_id) in [
            ("shop_missing", "char_missing", Some("char_missing")),
            ("shop_token", "测试召唤物", Some("token_test")),
            ("shop_diy", "shop_diy", None),
        ] {
            let entry = stronghold_entry(&app, season, &format!("operators/{id}")).await;
            let data = structured(&entry);
            assert_eq!(data["name"], name);
            if let Some(target_id) = target_id {
                assert_eq!(data["links"][0]["target_id"], target_id);
                assert!(data["links"][0].get("target").is_none());
            } else {
                assert_eq!(data["links"], json!([]));
                assert_eq!(data["bond_ids"], json!([]));
                assert_eq!(data["garrison_ids"], json!([]));
            }
        }

        let cached_datasets = app.snapshot().datasets.len();
        for (pattern, total) in [
            ("见行者", 8),
            ("炎.*干员", 12),
            (
                "卫戍协议.*act1autochess.*策略.*重点监护.*攻击力提升.*Strategies",
                1,
            ),
            ("在场6名干员", 1),
        ] {
            let result = call(
                &app,
                "search",
                json!({
                    "scope":"modes","path_prefix":"/stronghold_protocol","pattern":pattern
                }),
            )
            .await;
            let results = &structured(&result)["results"];
            let paths = paths(results);
            assert_eq!(paths.len(), total, "{pattern}: {paths:?}");
            assert!(paths.is_sorted());
            for hit in results.as_array().unwrap() {
                let entry = call(&app, "get_mode_entry", json!({"path":hit["path"]})).await;
                assert_eq!(structured(&entry)["name"], hit["name"]);
                assert!(!hit["text"].as_str().unwrap().contains("<@"));
            }
        }
        if backend == "sqlite" {
            assert_eq!(app.snapshot().datasets.len(), cached_datasets);
        }
    }
}

#[tokio::test]
async fn stronghold_handles_null_collections_and_empty_mode_metadata() {
    let mut source = stronghold();
    source["basicInfo"] = Value::Null;
    let seasons = &mut source["activity"]["AUTOCHESS_SEASON"];
    for key in [
        "modeDataDict",
        "bandDataListDict",
        "bondInfoDict",
        "bossInfoDict",
        "effectInfoDataDict",
        "garrisonDataDict",
        "charShopChessDatas",
        "charChessDataDict",
        "trapChessDataDict",
    ] {
        seasons["act1autochess"][key] = Value::Null;
    }
    seasons["act1autochess"]["stageDatasDict"]["act1autochess_m02"]["mode"] = Value::Null;
    seasons["act2autochess"]["modeDataDict"]["mode_training_1"]["name"] = json!("");
    let fixture = Fixture::new(&[(ACTIVITY_TABLE, &source.to_string())], &[]);

    for backend in BACKENDS {
        let app = fixture.app(backend);
        let listing = call(&app, "list_modes", json!({"path":"/stronghold_protocol"})).await;
        assert_eq!(
            structured(&listing)["items"][0]["name"],
            "卫戍协议 (act1autochess)"
        );
        let act1 = call(
            &app,
            "list_modes",
            json!({"path":"/stronghold_protocol/act1autochess"}),
        )
        .await;
        assert_eq!(
            paths(&structured(&act1)["items"]),
            ["/stronghold_protocol/act1autochess/stages"]
        );
        let cases = [
            (
                "act1autochess",
                "act1autochess_m01",
                json!([{"id":"mode_training_1"},{"id":"mode_unlisted"}]),
            ),
            (
                "act2autochess",
                "act1autochess_m01",
                json!([{"id":"mode_training_1"}]),
            ),
            ("act1autochess", "act1autochess_m02", json!([])),
        ];
        for (season, stage_id, modes) in cases {
            let path = format!("/stronghold_protocol/{season}/stages/{stage_id}");
            let entry = call(&app, "get_mode_entry", json!({"path":path})).await;
            assert_eq!(structured(&entry)["modes"], modes);
            assert_eq!(content(&entry).contains(" · 模式："), modes != json!([]));
        }
    }

    let fixture = Fixture::new(
        &[(
            ACTIVITY_TABLE,
            r#"{"activity":{"AUTOCHESS_SEASON":{
        "act1autochess":{"stageDatasDict":null}, "act2autochess":{}
    }}}"#,
        )],
        &[],
    );
    for backend in BACKENDS {
        let app = fixture.app(backend);
        for season in ["act1autochess", "act2autochess"] {
            let empty = call(
                &app,
                "list_modes",
                json!({"path":format!("/stronghold_protocol/{season}")}),
            )
            .await;
            assert_eq!(structured(&empty)["items"], json!([]));
        }
    }
}

#[tokio::test]
async fn stronghold_supports_versioned_autochess_block_and_picks_latest_version() {
    let mut source = stronghold();
    let v3_1 = json!({
        "stageDatasDict": {
            "act3autochess_m01": { "weight": 40, "mode": ["mode_single_1"] }
        },
        "modeDataDict": {
            "mode_single_1": { "name": "初版模式" }
        }
    });
    let v3_1_1 = json!({
        "stageDatasDict": {
            "act3autochess_m01": { "weight": 50, "mode": ["mode_single_1"] }
        },
        "modeDataDict": {
            "mode_single_1": { "name": "规程模式" }
        }
    });
    source["basicInfo"]["act3autochess"] = json!({ "name": "卫戍协议:规程" });
    source["activity"]["AUTOCHESS"] = json!({
        "act3autochess": {
            "V3_1": v3_1,
            "V3_1_1": v3_1_1
        }
    });

    let fixture = Fixture::new(&[(ACTIVITY_TABLE, &source.to_string())], &[]);
    for backend in BACKENDS {
        let app = fixture.app(backend);
        let seasons = call(&app, "list_modes", json!({"path":"/stronghold_protocol"})).await;
        assert_eq!(
            paths(&structured(&seasons)["items"]),
            vec![
                "/stronghold_protocol/act1autochess",
                "/stronghold_protocol/act2autochess",
                "/stronghold_protocol/act3autochess",
            ]
        );
        let stage = call(
            &app,
            "get_mode_entry",
            json!({"path":"/stronghold_protocol/act3autochess/stages/act3autochess_m01"}),
        )
        .await;
        assert_eq!(structured(&stage)["weight"], 50);
        assert_eq!(structured(&stage)["modes"][0]["name"], "规程模式");
    }
}

#[tokio::test]
async fn mode_prefixes_follow_path_segments() {
    let mut source = roguelike();
    source["topics"]["rogue_10"] = json!({"name":"用于验证路径边界的主题"});
    source["details"]["rogue_10"] = source["details"]["rogue_1"].clone();
    let fixture = Fixture::new(&[(ROGUE_TABLE, &source.to_string())], &[]);
    for backend in BACKENDS {
        let app = fixture.app(backend);
        for (prefix, total) in [
            ("/", 3),
            ("integrated_strategies/rogue_1/", 1),
            ("/integrated_strategies/rogue_10", 1),
            ("/integrated_strategies/rogue_1/relic/rogue_1_relic_a05", 1),
            ("/integrated_strategies/rogue_1/relic/rogue_1_relic_a", 0),
        ] {
            let result = call(
                &app,
                "search",
                json!({"scope":"modes","pattern":"残破合影","path_prefix":prefix}),
            )
            .await;
            let data = structured(&result);
            assert_eq!(data["total"], total);
            for path in paths(&data["results"]) {
                let canonical = data["path_prefix"].as_str().unwrap();
                assert!(
                    canonical == "/"
                        || path == canonical
                        || path.starts_with(&format!("{canonical}/"))
                );
            }
        }
        let limited = call(
            &app,
            "search",
            json!({"scope":"modes","pattern":"残破合影","max_results":1}),
        )
        .await;
        assert_eq!(structured(&limited)["total"], 1);

        let invalid = call(
            &app,
            "search",
            json!({"scope":"items","pattern":"x","path_prefix":"/"}),
        )
        .await;
        assert_eq!(content(&invalid), "path_prefix 仅适用于 scope=modes。");
        let blank = call(
            &app,
            "search",
            json!({"scope":"items","pattern":"x","path_prefix":"  "}),
        )
        .await;
        let default = call(&app, "search", json!({"scope":"items","pattern":"x"})).await;
        assert_eq!(blank, default);
        let invalid = call(
            &app,
            "search",
            json!({"scope":"modes","pattern":"x","path_prefix":"/integrated_strategies//rogue_1"}),
        )
        .await;
        assert!(content(&invalid).contains("玩法路径无效"));
        let bad_regex = call(&app, "search", json!({"scope":"modes","pattern":"["})).await;
        assert!(content(&bad_regex).contains("正则表达式无效"));
    }
}

#[tokio::test]
async fn missing_tables_and_optional_blocks_are_silently_omitted() {
    let missing_tables = Fixture::new(&[], &[]);
    for backend in BACKENDS {
        let app = missing_tables.app(backend);
        let root = call(&app, "list_modes", json!({})).await;
        assert_eq!(structured(&root)["items"], json!([]));
        assert!(structured(&root).get("errors").is_none());
        assert_eq!(app.snapshot().datasets.len(), 2);
    }
    for activity in [
        r#"{"activity":{"AUTOCHESS_VERIFY1":{"act1vautochess":{}}}}"#,
        r#"{"activity":{"AUTOCHESS_SEASON":null}}"#,
        r#"{"activity":{"AUTOCHESS_SEASON":{}}}"#,
    ] {
        let fixture = Fixture::new(
            &[
                (ROGUE_TABLE, &roguelike().to_string()),
                (ACTIVITY_TABLE, activity),
            ],
            &[],
        );
        for backend in BACKENDS {
            let app = fixture.app(backend);
            let root = call(&app, "list_modes", json!({})).await;
            let root = structured(&root);
            assert_eq!(paths(&root["items"]), ["/integrated_strategies"]);
            assert!(root.get("errors").is_none());
        }
    }
}

#[tokio::test]
async fn corrupt_mounts_warn_at_root_and_error_on_direct_access() {
    for (file, source, broken, healthy_file, healthy_source, healthy) in [
        (
            ROGUE_TABLE,
            "{broken",
            "/integrated_strategies",
            ACTIVITY_TABLE,
            stronghold(),
            "/stronghold_protocol",
        ),
        (
            ACTIVITY_TABLE,
            r#"{"activity":{"AUTOCHESS_SEASON":[]}}"#,
            "/stronghold_protocol",
            ROGUE_TABLE,
            roguelike(),
            "/integrated_strategies",
        ),
    ] {
        let fixture = Fixture::new(
            &[(file, source), (healthy_file, &healthy_source.to_string())],
            &[],
        );
        for backend in BACKENDS {
            let app = fixture.app(backend);
            let outcome = dispatch(&app, "list_modes", json!({})).await;
            assert!(content(&outcome.render(OutputChannel::Structured)).contains("警告"));
            let root = outcome.render(OutputChannel::Both);
            assert!(content(&root).contains("警告"));
            assert_eq!(paths(&structured(&root)["items"]), [healthy]);
            let errors = structured(&root)["errors"].as_array().unwrap();
            assert_eq!(errors.len(), 1);
            assert_eq!(errors[0]["path"], broken);
            let error = errors[0]["message"].as_str().unwrap();
            assert!(error.contains(file));
            assert!(error.contains("JSON parse failure"));
            for (tool, args) in [
                ("list_modes", json!({"path":broken})),
                ("get_mode_entry", json!({"path":format!("{broken}/entry")})),
                (
                    "search",
                    json!({"scope":"modes","path_prefix":broken,"pattern":"x"}),
                ),
            ] {
                let result = call(&app, tool, args).await;
                assert!(result.get("structuredContent").is_none());
                assert_eq!(content(&result), error);
            }
            let search = dispatch(&app, "search", json!({"scope":"modes","pattern":"."})).await;
            let summary = search.render(OutputChannel::Structured);
            assert!(content(&summary).ends_with(&format!("> 警告 `{broken}`：{error}")));
            let search = search.render(OutputChannel::Both);
            assert!(structured(&search)["total"].as_u64().unwrap() > 0);
            assert_eq!(structured(&search)["errors"], json!(errors));
            assert_eq!(app.snapshot().datasets.len(), 1);
        }
    }
}

#[tokio::test]
async fn json_source_io_failure_is_reported_and_retried() {
    let fixture = Fixture::new(&[], &[]);
    let path = fixture.excel_dir().join(ROGUE_TABLE);
    fs::create_dir(&path).unwrap();
    let app = fixture.app("json");
    let view = app.snapshot();
    let result = call(&app, "list_modes", json!({})).await;
    assert_eq!(
        structured(&result)["errors"][0]["path"],
        "/integrated_strategies"
    );
    assert_eq!(view.datasets.len(), 1);

    fs::remove_dir(&path).unwrap();
    fs::write(path, roguelike().to_string()).unwrap();
    let result = prts_mcp_rust::domain::modes::list_modes(&view, None, 50, 0).unwrap();
    assert!(result.errors.is_empty());
    assert_eq!(result.items[0].path, "/integrated_strategies");
    assert_eq!(view.datasets.len(), 2);
}

fn roguelike_with_theme_modules() -> Value {
    let mut source = roguelike();
    source["topics"]["rogue_4"]["moduleTypes"] = json!(["FRAGMENT", "DISASTER", "NODE_UPGRADE"]);
    source["modules"] = json!({
        "rogue_2": {
            "sanCheck": {"sanRanges": [
                {"sanMax":100,"diceGroupId":"group_1","description":"<通明>阴影退避","sanDungeonEffect":"SAN_EFFECT_0"},
                {"sanMax":100,"description":"<@ro2.light>仅有样式</>","sanDungeonEffect":"SAN_EFFECT_1"}
            ]},
            "dice": {"dice":{
                "different_map_key":{"diceId":"die_1","diceFaceCount":6,"description":"骰子说明",
                    "upgradeDiceId":"die_2","battleDiceId":"battle_1"},
                "die_2":{"diceId":"die_2","diceFaceCount":8,"description":"升级后的骰子"}
            }}
        },
        "rogue_3": {
            "chaos": {"chaosDatas":{
                "chaos_1":{"chaosId":"chaos_1","level":0,"name":"去量化","functionDesc":"提升坍缩值",
                    "desc":"自然数变得模糊","prevChaosId":null,"nextChaosId":"chaos_2"}
            }},
            "totemBuff": {
                "totemBuffDatas":{"totem_1":{"totemId":"totem_1","color":"RED","pos":"LOCATION","rhythm":"无可赦",
                    "normalDesc":"选择右侧节点","synergyDesc":"协同","archiveDesc":"档案","combineGroupName":"normal"}},
                "subBuffs":{"buff_1":{"subBuffId":"buff_1","name":"延续","desc":"<@ro3.get>首次宣告</>时不消耗",
                    "combinedDesc":"组合效果","info":"获得条件"}}
            },
            "vision": {"visionDatas":{"0":{"sightNum":2,"level":1,"canForesee":false,
                "status":"","desc1":"设备失效","desc2":"前方道路更加清晰"}}}
        },
        "rogue_4": {
            "fragment": {"fragmentData":{"thought_1":{"id":"thought_1","type":"WISH","value":4,"weight":5}},
                "fragmentTypeData":{"WISH":{"typeName":"遗愿"}}},
            "disaster": {"disasterData":{
                "epoch_1":{"id":"epoch_1","level":1,"name":"天灾年代","levelName":"成型期",
                    "type":"epoch","functionDesc":"天灾降临","desc":"碎石砸向大地"},
                "epoch_2":{"id":"epoch_2","level":2,"name":"天灾年代","levelName":"扩张期",
                    "type":"epoch","functionDesc":"额外天灾","desc":"晶花茁壮成长"}
            }},
            "nodeUpgrade": {"nodeUpgradeDataMap":{
                "REST":{"nodeType":"REST","permItemList":[
                    {"upgradeId":"node_update_1","nodeLevel":1,"nodeName":"安全的角落§1",
                        "costItemId":"thought_1","costItemCount":2,"desc":"消除年代影响"}
                ]},
                "EMPTY":{"nodeType":"EMPTY","permItemList":null}
            }}
        },
        "rogue_5": {
            "copper": {
                "copperData":{
                    "coin_a":{"luckyLevel":"MID","poemList":["熔铸技兴","炎币一统"],"layerCntDesc":"已投出{0}次"},
                    "coin_b":{"luckyLevel":"MID","poemList":{}},
                    "coin_c":{"luckyLevel":"MID","poemList":null}
                },
                "copperGildTypeData":{"gild_1":{"gildTypeId":"gild_1","gildName":"锈色","gildDesc":"源石锭+1"}}
            },
            "wrath": {"wrathData":{"wrath_1":{
                "id":"wrath_1","group":"wrath","level":1,"name":"戌绘","levelName":"朦胧",
                "functionDesc":"受到便符附着","desc":"敬刻十一卷生花","isPacified":false
            }}},
            "candle":{"candleTicketIdList":["candle_ticket"],"candleBattleStageIdList":["ro5_fs_1"]},
            "sky":{"nodeData":{"different_map_key":{"evtType":"ORIGIN","name":"起点","desc":"无","isRepeatedly":false}}}
        },
        "rogue_6": {
            "weather": {
                "mainWeatherData":{"weather_a":{
                    "id":"weather_a","isPositive":false,"level":1,"levelName":"早期",
                    "name":"黑流地脉","type":"weather_1","functionDesc":"出现额外的猎犬","desc":"黑流无处不在"
                }},
                "subWeatherData":{"weather_b":{
                    "id":"weather_b","isPositive":true,"name":"改良","type":"sub_weather_1",
                    "functionDesc":"源石锭+2","desc":"还有许多步骤"
                }}
            },
            "scrap": {
                "moveScrapData":{"scrap_m":{"scrapId":"scrap_m","scrapDesc":"移动至<color=#20b4a1>直线2格内</color>任意节点",
                    "sellPrice":1,"count":1,"range":"r-6","step":1}},
                "goodsScrapData":{"scrap_g":{"scrapId":"scrap_g","scrapDesc":"可以培育","sellPrice":2}},
                "passiveScrapData":{"scrap_p":{"scrapId":"scrap_p","scrapDesc":"提升攻击速度","sellPrice":3}},
                "scrapTypeData":{"MOVE":{"typeName":"加工品"},"GOODS":{"typeName":"自然物"},"PASSIVE":{"typeName":"概念体"}}
            },
            "gridZone":{"buoyItemDatas":{"different_map_key":{"itemId":"buoy_1","isVisible":true}}}
        }
    });
    for (theme, id, kind, name, usage, description) in [
        (
            "rogue_2",
            "die_1",
            "DICE_TYPE",
            "六面骰子",
            "投下决定事件",
            "骰子背景",
        ),
        (
            "rogue_3",
            "totem_1",
            "TOTEM",
            "黜人",
            "选择相邻节点",
            "万钧罪责无可赦",
        ),
        (
            "rogue_4",
            "thought_1",
            "FRAGMENT",
            "纯白花瓣",
            "用于解读",
            "新的世界",
        ),
        (
            "rogue_5",
            "coin_a",
            "COPPER",
            "大炎通宝",
            "平平无奇",
            "随处可见",
        ),
        (
            "rogue_6",
            "scrap_m",
            "SCRAP",
            "报废轮子",
            "可以移动",
            "继续损坏",
        ),
        (
            "rogue_6",
            "buoy_1",
            "NODE_BUOY",
            "流窜“居民”",
            "占领了这个地方",
            "必须经过恶战",
        ),
    ] {
        source["details"][theme]["items"][id] = json!({
            "id":id,"type":kind,"name":name,"usage":usage,"description":description,"unlockCondDesc":"已解锁"
        });
    }
    source["details"]["rogue_5"]["archiveComp"] = json!({"copper":{
        "coppers":{
            "group":{"id":"coin_1","displayCopperId":"coin_a","archiveType":"COPPER",
                "copperType":"BLANK","coppersInGroup":["coin_a","coin_b","coin_c"]},
            "gild_1":{"id":"gild_1","displayCopperId":null,"archiveType":"GILD",
                "copperType":"NONE","coppersInGroup":{}},
            "MID":{"id":"MID","displayCopperId":null,"archiveType":"LUCK",
                "copperType":"NONE","coppersInGroup":{}}
        },
        "copperTypes":{"BLANK":{"typeName":"随盒赠钱"}},
        "luckyLevels":{"MID":{"luckyLevel":"MID","luckyName":"衡钱","luckyDesc":"无灾则安","luckyUsage":"效果均衡"}}
    }});
    source
}

#[tokio::test]
async fn theme_modules_require_declarations_and_projectable_entries() {
    let mut source = roguelike_with_theme_modules();
    source["modules"]["rogue_1"] = source["modules"]["rogue_2"].clone();
    source["topics"]["rogue_2"]["moduleTypes"] = json!(["SANCHECK", "dice", "CHAOS"]);
    source["modules"]["rogue_2"]["sanCheck"]["sanRanges"] = Value::Null;
    source["modules"]["rogue_2"]["chaos"] = Value::Null;
    source["modules"]["rogue_4"]["nodeUpgrade"] = json!({"nodeUpgradeDataMap":{
        "REST":{"nodeType":"REST","permItemList":null}
    }});
    source["modules"]["rogue_5"]["copper"] = json!({"copperData":null,"copperGildTypeData":null});
    source["details"]["rogue_5"]["archiveComp"]["copper"] = json!({"coppers": {
        "MID":{"id":"MID","archiveType":"LUCK","copperType":"NONE","coppersInGroup":{}}
    },"luckyLevels":null});
    source["topics"]["rogue_6"]["moduleTypes"] = Value::Null;
    let fixture = Fixture::new(&[(ROGUE_TABLE, &source.to_string())], &[]);
    for backend in BACKENDS {
        let app = fixture.app(backend);
        for (theme, absent) in [
            ("rogue_1", &["light", "dice"][..]),
            ("rogue_2", &["light", "dice", "collapsal_paradigm"]),
            ("rogue_4", &["node_upgrade"]),
            ("rogue_5", &["coin", "candle"]),
            ("rogue_6", &["grid_zone", "weather", "scrap"]),
        ] {
            let path = format!("/integrated_strategies/{theme}");
            let result = call(&app, "list_modes", json!({"path":path})).await;
            let items = paths(&structured(&result)["items"]);
            for directory in absent {
                assert!(
                    !items.contains(&format!("{path}/{directory}").as_str()),
                    "{backend}: {path}/{directory}"
                );
            }
            if theme == "rogue_1" {
                assert_eq!(
                    items,
                    [
                        "/integrated_strategies/rogue_1/ending",
                        "/integrated_strategies/rogue_1/relic",
                    ]
                );
            }
        }

        let result = call(&app, "list_modes", json!({"path":"/integrated_strategies"})).await;
        let topics = structured(&result)["items"].as_array().unwrap();
        assert_eq!(topics[0]["subtitle"], "模块：无");
        assert_eq!(topics[4]["subtitle"], "模块：COPPER、WRATH、CANDLE、SKY");

        let result = call(
            &app,
            "search",
            json!({"scope":"modes","pattern":"通明|投下决定事件|报废轮子"}),
        )
        .await;
        assert_eq!(structured(&result)["total"], 0, "{backend}");
    }
}

#[tokio::test]
async fn theme_modules_browse_and_read_on_both_backends() {
    let source = roguelike_with_theme_modules();
    let fixture = Fixture::new(&[(ROGUE_TABLE, &source.to_string())], &[]);
    let directories = [
        ("rogue_2", "light", "灯火与排异", "Light / Rejection", 2),
        ("rogue_2", "dice", "骰子", "Die", 2),
        (
            "rogue_3",
            "collapsal_paradigm",
            "坍缩范式",
            "Collapsal Paradigm",
            1,
        ),
        ("rogue_3", "foldartal", "密文板", "Foldartal", 2),
        ("rogue_3", "foldartal/sub_buff", "附魔", "Flair", 1),
        (
            "rogue_3",
            "interference",
            "抗干扰指数",
            "Anti-Interference",
            1,
        ),
        ("rogue_4", "thought", "思绪", "Thought", 1),
        ("rogue_4", "epoch", "时代", "Epoch", 2),
        ("rogue_4", "node_upgrade", "节点升级", "Node Upgrade", 1),
        ("rogue_5", "coin", "通宝", "Coin", 3),
        ("rogue_5", "coin/gild", "成色", "Gild", 1),
        ("rogue_5", "coin/luck", "币制", "Coin Tier", 1),
        ("rogue_5", "wrath", "岁时", "Wrath", 1),
        ("rogue_5", "sky_node", "洞天节点", "Sky Node", 1),
        ("rogue_6", "weather", "天气", "Weather", 2),
        ("rogue_6", "weather/sub", "副天气", "Sub-Weather", 1),
        ("rogue_6", "scrap", "引擎配件", "Scrap / Engine Part", 3),
        ("rogue_6", "grid_zone", "区域浮标", "Grid Zone Buoy", 1),
    ];
    let entries = theme_module_entries();

    for backend in BACKENDS {
        let app = fixture.app(backend);
        for (theme, directory, name, subtitle, count) in directories {
            let path = format!("/integrated_strategies/{theme}/{directory}");
            let (parent, _) = path.rsplit_once('/').unwrap();
            let result = call(&app, "list_modes", json!({"path":parent})).await;
            let items = structured(&result)["items"].as_array().unwrap();
            let item = items.iter().find(|item| item["path"] == path).unwrap();
            assert_eq!(
                item,
                &json!({
                    "type":"dir","path":path,"name":name,"subtitle":subtitle,"count":count
                }),
                "{backend}: {path}"
            );
        }
        for (path, name, expected_fields) in &entries {
            let path = format!("/integrated_strategies/{path}");
            let result = call(&app, "get_mode_entry", json!({"path":path})).await;
            let entry = structured(&result);
            assert_eq!(entry["name"], *name, "{backend}: {path}");
            assert_eq!(entry["path"], path);
            assert_eq!(entry["type"], "entry");
            for (field, value) in expected_fields.as_object().unwrap() {
                assert_eq!(entry.get(field), Some(value), "{backend}: {path} {field}");
            }
            assert!(content(&result).starts_with(&format!("# {name}\n")));
        }

        let result = call(
            &app,
            "list_modes",
            json!({"path":"/integrated_strategies/rogue_4/epoch"}),
        )
        .await;
        let items = structured(&result)["items"].as_array().unwrap();
        assert_eq!(items[0]["name"], items[1]["name"]);
        assert_eq!(items[0]["subtitle"], "萨卡兹的无终奇语 · 成型期");
        assert_eq!(items[1]["subtitle"], "萨卡兹的无终奇语 · 扩张期");

        let result = call(
            &app,
            "list_modes",
            json!({"path":"/integrated_strategies/rogue_5/coin"}),
        )
        .await;
        assert_eq!(
            paths(&structured(&result)["items"]),
            [
                "/integrated_strategies/rogue_5/coin/coin_1",
                "/integrated_strategies/rogue_5/coin/gild",
                "/integrated_strategies/rogue_5/coin/luck",
            ]
        );
        let result = call(
            &app,
            "get_mode_entry",
            json!({"path":"/integrated_strategies/rogue_6/scrap/scrap_g"}),
        )
        .await;
        assert!(structured(&result).get("count").is_none());
    }
}

fn theme_module_entries() -> Vec<(&'static str, &'static str, Value)> {
    vec![
        (
            "rogue_2/light/san_100",
            "通明",
            json!({"san_max":100,"dice_group_id":"group_1",
            "description":"<通明>阴影退避","san_dungeon_effect":"SAN_EFFECT_0"}),
        ),
        (
            "rogue_2/light/range_1",
            "灯火 ≤ 100",
            json!({"san_max":100,"san_dungeon_effect":"SAN_EFFECT_1"}),
        ),
        (
            "rogue_2/dice/die_1",
            "六面骰子",
            json!({"id":"die_1","face_count":6,"description":"骰子说明",
            "usage":"投下决定事件","upgrade_dice_id":"die_2","battle_dice_id":"battle_1"}),
        ),
        (
            "rogue_2/dice/die_2",
            "die_2",
            json!({"id":"die_2","face_count":8,"upgrade_dice_id":null}),
        ),
        (
            "rogue_3/collapsal_paradigm/chaos_1",
            "去量化",
            json!({"id":"chaos_1","level":0,
            "prev_chaos_id":null,"next_chaos_id":"chaos_2","function_desc":"提升坍缩值","desc":"自然数变得模糊"}),
        ),
        (
            "rogue_3/foldartal/totem_1",
            "黜人",
            json!({"id":"totem_1","color":"RED","pos":"LOCATION","rhythm":"无可赦",
            "usage":"选择相邻节点","normal_desc":"选择右侧节点","synergy_desc":"协同","archive_desc":"档案","combine_group_name":"normal"}),
        ),
        (
            "rogue_3/foldartal/sub_buff/buff_1",
            "延续",
            json!({"id":"buff_1","desc":"<@ro3.get>首次宣告</>时不消耗",
            "combined_desc":"组合效果","info":"获得条件"}),
        ),
        (
            "rogue_3/interference/0",
            "抗干扰 2",
            json!({"sight_num":2,"level":1,"can_foresee":false,
            "status":"","desc1":"设备失效","desc2":"前方道路更加清晰"}),
        ),
        (
            "rogue_4/thought/thought_1",
            "纯白花瓣",
            json!({"id":"thought_1","fragment_type":"WISH","fragment_type_name":"遗愿",
            "value":4,"weight":5,"usage":"用于解读","description":"新的世界","unlock_cond_desc":"已解锁"}),
        ),
        (
            "rogue_4/epoch/epoch_1",
            "天灾年代",
            json!({"id":"epoch_1","disaster_type":"epoch","level":1,
            "level_name":"成型期","function_desc":"天灾降临","desc":"碎石砸向大地"}),
        ),
        (
            "rogue_4/node_upgrade/node_update_1",
            "安全的角落§1",
            json!({"node_type":"REST","node_level":1,
            "node_name":"安全的角落§1","desc":"消除年代影响","cost_item_id":"thought_1","cost_item_count":2}),
        ),
        (
            "rogue_5/coin/coin_1",
            "大炎通宝",
            json!({"id":"coin_1","display_copper_id":"coin_a",
            "variant_count":3,"copper_type":"BLANK","copper_type_name":"随盒赠钱","lucky_level":"MID",
            "lucky_level_name":"衡钱","usage":"平平无奇","description":"随处可见","poem_list":["熔铸技兴","炎币一统"],
            "layer_cnt_desc":"已投出{0}次"}),
        ),
        (
            "rogue_5/coin/gild/gild_1",
            "锈色",
            json!({"gild_type_id":"gild_1","gild_desc":"源石锭+1"}),
        ),
        (
            "rogue_5/coin/luck/MID",
            "衡钱",
            json!({"lucky_level":"MID","lucky_desc":"无灾则安","lucky_usage":"效果均衡"}),
        ),
        (
            "rogue_5/wrath/wrath_1",
            "戌绘",
            json!({"id":"wrath_1","group":"wrath","level":1,
            "level_name":"朦胧","is_pacified":false,"function_desc":"受到便符附着","desc":"敬刻十一卷生花"}),
        ),
        (
            "rogue_5/sky_node/origin",
            "起点",
            json!({"evt_type":"ORIGIN","desc":"无","is_repeatedly":false}),
        ),
        (
            "rogue_6/weather/weather_a",
            "黑流地脉",
            json!({"id":"weather_a","is_positive":false,"level":1,
            "level_name":"早期","weather_type":"weather_1","function_desc":"出现额外的猎犬","desc":"黑流无处不在"}),
        ),
        (
            "rogue_6/weather/sub/weather_b",
            "改良",
            json!({"id":"weather_b","is_positive":true,
            "weather_type":"sub_weather_1","function_desc":"源石锭+2","desc":"还有许多步骤"}),
        ),
        (
            "rogue_6/scrap/scrap_m",
            "报废轮子",
            json!({"id":"scrap_m","scrap_type":"MOVE","scrap_type_name":"加工品",
            "sell_price":1,"scrap_desc":"移动至<color=#20b4a1>直线2格内</color>任意节点","description":"继续损坏",
            "count":1,"range":"r-6","step":1}),
        ),
        (
            "rogue_6/scrap/scrap_g",
            "scrap_g",
            json!({"id":"scrap_g","scrap_type":"GOODS","scrap_type_name":"自然物"}),
        ),
        (
            "rogue_6/scrap/scrap_p",
            "scrap_p",
            json!({"id":"scrap_p","scrap_type":"PASSIVE","scrap_type_name":"概念体"}),
        ),
        (
            "rogue_6/grid_zone/buoy_1",
            "流窜“居民”",
            json!({"id":"buoy_1","is_visible":true,
            "usage":"占领了这个地方","description":"必须经过恶战"}),
        ),
    ]
}

#[tokio::test]
async fn theme_module_search_indexes_aliases_categories_and_cleaned_text() {
    let source = roguelike_with_theme_modules();
    let fixture = Fixture::new(&[(ROGUE_TABLE, &source.to_string())], &[]);
    for backend in BACKENDS {
        let app = fixture.app(backend);
        for (pattern, path, category, snippet) in [
            (
                "水月.*骰子.*六面骰子.*die_1",
                "rogue_2/dice/die_1",
                "dice",
                "投下决定事件",
            ),
            (
                "萨米.*附魔.*延续.*首次宣告",
                "rogue_3/foldartal/sub_buff/buff_1",
                "sub_buff",
                "首次宣告时不消耗",
            ),
            (
                "天灾年代.*扩张期.*萨卡兹",
                "rogue_4/epoch/epoch_2",
                "epoch",
                "扩张期 · 额外天灾",
            ),
            (
                "界园.*通宝.*大炎通宝",
                "rogue_5/coin/coin_1",
                "coin",
                "随盒赠钱 · 平平无奇",
            ),
            (
                "黑流.*引擎配件.*报废轮子",
                "rogue_6/scrap/scrap_m",
                "scrap",
                "加工品 · 移动至直线2格内任意节点",
            ),
        ] {
            let result = call(&app, "search", json!({"scope":"modes","pattern":pattern})).await;
            let result = structured(&result);
            assert_eq!(result["total"], 1, "{backend}: {pattern}");
            let hit = &result["results"][0];
            assert_eq!(hit["category"], category);
            assert_eq!(hit["path"], format!("/integrated_strategies/{path}"));
            assert_eq!(hit["text"], snippet);
            let result = call(&app, "get_mode_entry", json!({"path":hit["path"]})).await;
            assert_eq!(structured(&result)["name"], hit["name"]);
            assert_eq!(structured(&result)["path"], hit["path"]);
        }
    }
}

#[tokio::test]
async fn versioned_season_joins_metadata_and_checks_enemy_identity() {
    let table = json!({
    "autoChessData":{
    "versionInfoDict":{"V3_1":{"versionId":"V3_1","activityId":"act3","seasonName":"规程","startTime":12,"endTime":34}},
    "bandDataDict":{"b":{"bandName":"阿米娅","unlockDesc":"通关"}},
    "bossInfoDict":{"a":{"enemyId":"combat","handbookEnemyId":"e1"},"b":{"handbookEnemyId":"e2"},"unused":{"enemyId":"x"}}},
    "activity":{"AUTOCHESS":{"act3":{"V3_1":{
    "bossInfoDict":{"a":{"bloodDataDict":{"m":123,"unknown":0}},"b":{}},
    "modeDataDict":{"m":{"name":"极速","difficulty":2,"inactiveBondIdList":["x"]}},
    "bandDataListDict":{"b":{"inactiveModeIdList":["m"],"effectId":"s","masterVictorCount":6}},
    "effectInfoDataDict":{"s":{"effectName":"众志合一"}}
    }}}}});
    let fixture = Fixture::new(
        &[
            (ACTIVITY_TABLE, &table.to_string()),
            (
                "enemy_handbook_table.json",
                r#"{"enemyData":{"e1":{"enemyId":"e1","name":"同名"},"e2":{"enemyId":"e2","name":"同名"}}}"#,
            ),
        ],
        &[],
    );
    for backend in BACKENDS {
        let app = fixture.app(backend);
        let boss = stronghold_entry(&app, "act3", "bosses/a").await;
        let row = structured(&boss);
        assert_eq!(row["name"], "同名");
        assert_eq!(row["enemy_id"], "combat");
        assert_eq!(row["blood_data_dict"], json!({"m":123,"unknown":0}));
        assert!(content(&boss).contains("极速"));
        let hits=call(&app,"search",json!({"scope":"modes","path_prefix":"/stronghold_protocol/act3/bosses","pattern":"极速.*123"})).await;
        assert_eq!(structured(&hits)["total"], 1);
        assert!(!structured(&hits)["results"][0]["text"]
            .as_str()
            .unwrap()
            .contains("123"));
        assert_eq!(row["links"][0]["target_id"], "e1");
        assert!(row["links"][0]["target"].is_null());
        let second = stronghold_entry(&app, "act3", "bosses/b").await;
        assert_eq!(
            structured(&second)["links"][0]["target"]["tool"],
            "get_enemy_info"
        );
        let mode = stronghold_entry(&app, "act3", "modes/m").await;
        assert_eq!(structured(&mode)["difficulty"], 2);
        let band = stronghold_entry(&app, "act3", "bands/b").await;
        assert_eq!(structured(&band)["band_name"], "阿米娅");
        assert!(content(&band).contains("极速"));
        for pattern in ["阿米娅", "众志合一"] {
            let result=call(&app,"search",json!({"scope":"modes","pattern":pattern,"path_prefix":"/stronghold_protocol/act3/bands"})).await;
            assert_eq!(structured(&result)["total"], 1);
        }
        let listing = call(&app, "list_modes", json!({"path":"/stronghold_protocol"})).await;
        assert!(structured(&listing)["items"][0]["subtitle"]
            .as_str()
            .unwrap()
            .contains("V3_1 · 规程 · Unix 12–34"));
    }
}

#[tokio::test]
async fn stronghold_links_stay_in_season_and_resolve_elite_members() {
    let mut table = stronghold_categories();
    let a = &mut table["activity"]["AUTOCHESS_SEASON"]["act1autochess"];
    a["charChessDataDict"]["shop_b"]["status"] = json!({"skillLevel":7,"charLevel":50});
    a["charShopChessDatas"]["shop_a"]["tmplId"] = json!("alt");
    a["bondInfoDict"]["yanShip"]["chessIdList"] = json!(["shop_b"]);
    a["charChessDataDict"]["shop_a"]["bondIds"] = json!([]);
    a["effectDescParamDataDict"] = json!({"bondeffect_yan":{"bondPhaseCountList":[3,6],"descParamInfos":[{"descParamBase":"atk","descParamPerStack":"ambiguous"}]}});
    a["effectBuffInfoDataDict"] = json!({"bondeffect_yan":[{"blackboard":[{"key":"atk","value":0.25},{"key":"ambiguous","value":1},{"key":"ambiguous","value":2}]}]});
    a["trapChessDataDict"]["equip_a"]["canFuse"] = json!(true);
    a["trapChessDataDict"]["equip_a"]["fuseWith"] = json!("equip_b");
    a["trapChessDataDict"]["equip_a"]["fuseResult"] = json!("missing");
    let fixture = Fixture::new(
        &[
            (ACTIVITY_TABLE, &table.to_string()),
            (CHARACTER_TABLE, r#"{"char_test":{"name":"见行者"}}"#),
        ],
        &[],
    );
    for backend in BACKENDS {
        let app = fixture.app(backend);
        let season = "act1autochess";
        let op = stronghold_entry(&app, season, "operators/shop_a").await;
        assert_eq!(structured(&op)["elite"]["status"]["skill_level"], 7);
        assert_eq!(structured(&op)["tmpl_id"], "alt");
        assert!(content(&op).contains("精锐驻防效果"));
        assert!(structured(&op)["links"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["target"]["args"]["path"]
                == "/stronghold_protocol/act1autochess/bonds/yanShip"));
        let bond = stronghold_entry(&app, season, "bonds/yanShip").await;
        assert_eq!(structured(&bond)["phase_counts"], json!([3, 6]));
        assert!(content(&bond).contains("见行者"));
        assert_eq!(structured(&bond)["effect_parameters"], json!({"atk":0.25}));
        let trap = stronghold_entry(&app, season, "traps/equip_a").await;
        assert!(!content(&trap).contains("时长：-1"));
        assert_eq!(structured(&trap)["fuse_result"], "missing");
        assert!(structured(&trap)["links"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["relation"] == "fuse_result"
                && l["target_id"] == "missing"
                && l.get("target").is_none()));
        for (entry, relation) in [(&op, "garrison"), (&bond, "member"), (&trap, "fuse_with")] {
            let links = structured(entry)["links"].as_array().unwrap();
            assert!(links.iter().any(|l| l["relation"] == relation));
            for l in links
                .iter()
                .filter(|l| l["target"]["tool"] == "get_mode_entry")
            {
                let args = &l["target"]["args"];
                assert!(args["path"]
                    .as_str()
                    .unwrap()
                    .starts_with("/stronghold_protocol/act1autochess/"));
                let result = call(&app, "get_mode_entry", args.clone()).await;
                assert_eq!(structured(&result)["path"], args["path"]);
            }
        }
    }
}

#[tokio::test]
async fn notes_and_members_find_their_parent_even_without_story_data() {
    const SQUAD: &str = "/integrated_strategies/rogue_3/monthly_squad/m";
    let mut source = roguelike();
    source["details"]["rogue_3"]["monthSquad"] = json!({"m":{
        "id":"m","teamName":"年长与新生","teamSubName":"<b>故人</b>",
        "teamChars":[{"teamCharId":"char_a"},{"teamCharId":"char_missing"}]
    }});
    let fixture = Fixture::new(
        &[
            (ROGUE_TABLE, &source.to_string()),
            (CHARACTER_TABLE, r#"{"char_a":{"name":"帕拉斯"}}"#),
        ],
        &[],
    );
    for backend in BACKENDS {
        let app = fixture.app(backend);
        for (pattern, path, evidence) in [
            ("十字路口", MIZUKI_ENDING, "十字路口 (note_1)"),
            ("note_2", MIZUKI_ENDING, "窃取神迹 (note_2)"),
            ("帕拉斯", SQUAD, "帕拉斯 (char_a)"),
            ("故人", SQUAD, "故人"),
            ("char_missing", SQUAD, "char_missing"),
        ] {
            let prefix = path.rsplit_once('/').unwrap().0;
            let result = call(
                &app,
                "search",
                json!({"scope":"modes","pattern":pattern,"path_prefix":prefix}),
            )
            .await;
            assert_eq!(paths(&structured(&result)["results"]), [path], "{pattern}");
            assert_search_snippet(&result, &[evidence]);
        }
    }
}

fn stronghold_version_fixture(versions: Value, metadata: Value) -> Value {
    let mut source = stronghold();
    source["basicInfo"]["act3autochess"] = json!({"name": "卫戍协议:规程"});
    source["autoChessData"] = metadata;
    source["activity"]["AUTOCHESS"] = json!({"act3autochess": versions});
    source
}

fn version_payload(
    stage_weight: i64,
    mode_name: &str,
    bond_desc: &str,
    band_hp: i64,
    extra_trap: bool,
) -> Value {
    let mut traps = json!({
        "equip_a": {
            "effectId": "equip",
            "giveBondId": "yanShip",
            "upgradeChessId": "equip_b",
            "canFuse": true,
            "fuseWith": "equip_b",
            "fuseResult": "equip_c"
        },
        "equip_b": {
            "effectId": "equip",
            "isGolden": true
        }
    });
    if extra_trap {
        traps["equip_c"] = json!({"effectId": "equip", "isGolden": true});
    }
    json!({
        "stageDatasDict": {
            "act3autochess_m01": {"weight": stage_weight, "mode": ["mode_single_1"]}
        },
        "modeDataDict": {
            "mode_single_1": {"name": mode_name}
        },
        "bondInfoDict": {
            "yanShip": {
                "name": "炎",
                "desc": bond_desc,
                "activeCount": 3,
                "effectId": "bondeffect_yan",
                "chessIdList": ["shop_a"]
            }
        },
        "bandDataListDict": {
            "band_bldsk": {"effectId": "strategy", "bandDesc": "策略说明", "totalHp": band_hp}
        },
        "effectInfoDataDict": {
            "strategy": {"effectName": "重点监护"},
            "equip": {"effectName": "炎国匕首", "effectDesc": "攻击力提升"},
            "bondeffect_yan": {"effectName": "炎盟约效果", "effectDesc": bond_desc}
        },
        "trapChessDataDict": traps,
        "charShopChessDatas": {
            "shop_a": {"charId": "char_test", "goldenChessId": "shop_b", "chessLevel": 2}
        },
        "charChessDataDict": {
            "shop_a": {"bondIds": ["yanShip"], "garrisonIds": ["garrison_a"]},
            "shop_b": {"garrisonIds": ["garrison_a"]}
        },
        "garrisonDataDict": {
            "garrison_a": {"garrisonDesc": format!("{mode_name}驻防效果"), "eventTypeDesc": "作战能力"}
        }
    })
}

#[test]
fn mode_tool_declarations_document_multiversion_browse_and_search() {
    let tools = registry();
    let list_modes = tools.iter().find(|t| t.name == "list_modes").unwrap();
    assert!(list_modes.declaration["description"]
        .as_str()
        .unwrap()
        .contains("versions/"));
    let list_path_desc = list_modes.declaration["inputSchema"]["properties"]["path"]["description"]
        .as_str()
        .unwrap();
    assert!(list_path_desc.contains("/versions"));

    let search = tools.iter().find(|t| t.name == "search").unwrap();
    let search_desc = search.declaration["description"].as_str().unwrap();
    assert!(search_desc.contains("最新版本"));
    assert!(search_desc.contains("path_prefix"));
    let prefix_desc = search.declaration["inputSchema"]["properties"]["path_prefix"]["description"]
        .as_str()
        .unwrap();
    assert!(prefix_desc.contains("最新视图"));
    assert!(prefix_desc.contains("versions"));
}

#[tokio::test]
async fn stronghold_multiversion_views_keep_single_version_and_2_to_1_stability() {
    let v3_1 = version_payload(40, "初版模式", "炎初版描述", 25, false);
    let v3_1_1 = version_payload(50, "规程模式", "炎新版描述", 30, true);
    let meta = json!({
        "versionInfoDict": {
            "V3_1": {"versionId": "V3_1", "activityId": "act3autochess", "seasonName": "规程初版", "startTime": 100, "endTime": 200},
            "V3_1_1": {"versionId": "V3_1_1", "activityId": "act3autochess", "seasonName": "规程修订", "startTime": 201, "endTime": 300}
        }
    });

    // Two-version snapshot (V3_1 + V3_1_1)
    let two_versions =
        stronghold_version_fixture(json!({"V3_1": v3_1, "V3_1_1": v3_1_1}), meta.clone());
    let fixture_two = Fixture::new(
        &[
            (ACTIVITY_TABLE, &two_versions.to_string()),
            (CHARACTER_TABLE, r#"{"char_test":{"name":"见行者"}}"#),
            (
                STAGE_TABLE,
                r#"{"stages":{"act3autochess_m01":{"name":"规程一关"}}}"#,
            ),
        ],
        &[],
    );

    // One-version snapshot after 2 -> 1 reduction (V3_1 removed, V3_1_1 remains)
    let one_version = stronghold_version_fixture(json!({"V3_1_1": v3_1_1}), meta);
    let fixture_one = Fixture::new(
        &[
            (ACTIVITY_TABLE, &one_version.to_string()),
            (CHARACTER_TABLE, r#"{"char_test":{"name":"见行者"}}"#),
        ],
        &[],
    );

    for backend in BACKENDS {
        let app = fixture_two.app(backend);

        // Unversioned AUTOCHESS_SEASON mounts no versions/
        let act1_dirs = call(
            &app,
            "list_modes",
            json!({"path": "/stronghold_protocol/act1autochess"}),
        )
        .await;
        assert!(!paths(&structured(&act1_dirs)["items"])
            .contains(&"/stronghold_protocol/act1autochess/versions"));
        let missing_versions = call(
            &app,
            "list_modes",
            json!({"path": "/stronghold_protocol/act1autochess/versions"}),
        )
        .await;
        assert!(content(&missing_versions).contains("未找到玩法路径"));
        let unversioned_search = call(
            &app,
            "search",
            json!({"scope": "modes", "pattern": ".", "path_prefix": "/stronghold_protocol/act1autochess/versions"}),
        )
        .await;
        assert_eq!(structured(&unversioned_search)["total"], 0);

        // Two-version season exposes both default categories and versions/
        let act3_dirs = call(
            &app,
            "list_modes",
            json!({"path": "/stronghold_protocol/act3autochess"}),
        )
        .await;
        let act3_items = structured(&act3_dirs)["items"].as_array().unwrap();
        let versions_dir = act3_items.last().unwrap();
        assert_eq!(
            versions_dir["path"],
            "/stronghold_protocol/act3autochess/versions"
        );
        assert_eq!(versions_dir["type"], "dir");
        assert_eq!(versions_dir["name"], "版本");
        assert_eq!(versions_dir["count"], 2);
        assert_eq!(
            versions_dir["subtitle"],
            "共 2 个版本，默认 V3_1_1。将本目录路径作为 search 的 path_prefix 可跨版本搜索。"
        );

        // Listing versions/ with and without trailing slash
        let versions_list = call(
            &app,
            "list_modes",
            json!({"path": "/stronghold_protocol/act3autochess/versions/"}),
        )
        .await;
        let v_items = structured(&versions_list)["items"].as_array().unwrap();
        assert_eq!(
            paths(&structured(&versions_list)["items"]),
            [
                "/stronghold_protocol/act3autochess/versions/V3_1",
                "/stronghold_protocol/act3autochess/versions/V3_1_1",
            ]
        );
        assert_eq!(v_items[0]["subtitle"], "规程初版 · Unix 100–200");
        assert_eq!(v_items[1]["subtitle"], "默认 · 规程修订 · Unix 201–300");

        // Listing explicit version directory and its category subdirectory
        let v3_1_cats = call(
            &app,
            "list_modes",
            json!({"path": "/stronghold_protocol/act3autochess/versions/V3_1"}),
        )
        .await;
        let v3_1_cat_items = structured(&v3_1_cats)["items"].as_array().unwrap();
        assert_eq!(
            paths(&structured(&v3_1_cats)["items"]),
            [
                "/stronghold_protocol/act3autochess/versions/V3_1/bands",
                "/stronghold_protocol/act3autochess/versions/V3_1/bonds",
                "/stronghold_protocol/act3autochess/versions/V3_1/effects",
                "/stronghold_protocol/act3autochess/versions/V3_1/garrisons",
                "/stronghold_protocol/act3autochess/versions/V3_1/modes",
                "/stronghold_protocol/act3autochess/versions/V3_1/operators",
                "/stronghold_protocol/act3autochess/versions/V3_1/stages",
                "/stronghold_protocol/act3autochess/versions/V3_1/traps",
            ]
        );
        for item in v3_1_cat_items {
            assert_eq!(item["type"], "dir");
            assert!(item["count"].as_u64().unwrap() >= 1);
        }

        let v3_1_stages = call(
            &app,
            "list_modes",
            json!({"path": "/stronghold_protocol/act3autochess/versions/V3_1/stages"}),
        )
        .await;
        let v3_1_stage_items = structured(&v3_1_stages)["items"].as_array().unwrap();
        assert_eq!(
            paths(&structured(&v3_1_stages)["items"]),
            ["/stronghold_protocol/act3autochess/versions/V3_1/stages/act3autochess_m01"]
        );
        assert_eq!(v3_1_stage_items[0]["type"], "entry");
        assert_eq!(
            v3_1_stage_items[0]["subtitle"],
            "卫戍协议:规程 (act3autochess · V3_1)"
        );

        // Default view and explicit latest view have identical facts, differing only in path/subtitle/internal links
        for entry_rel in [
            "stages/act3autochess_m01",
            "bonds/yanShip",
            "bands/band_bldsk",
            "operators/shop_a",
            "garrisons/garrison_a",
            "traps/equip_a",
        ] {
            let def_path = format!("/stronghold_protocol/act3autochess/{entry_rel}");
            let exp_path =
                format!("/stronghold_protocol/act3autochess/versions/V3_1_1/{entry_rel}");
            let def = call(&app, "get_mode_entry", json!({"path": def_path})).await;
            let exp = call(&app, "get_mode_entry", json!({"path": exp_path})).await;
            let def_s = structured(&def);
            let exp_s = structured(&exp);
            assert_eq!(def_s["path"], def_path);
            assert_eq!(exp_s["path"], exp_path);
            assert_eq!(def_s["subtitle"], "卫戍协议:规程 (act3autochess)");
            assert_eq!(exp_s["subtitle"], "卫戍协议:规程 (act3autochess · V3_1_1)");
            assert_eq!(def_s["name"], exp_s["name"]);
            if entry_rel == "stages/act3autochess_m01" {
                assert_eq!(def_s["weight"], 50);
                assert_eq!(exp_s["weight"], 50);
            } else if entry_rel == "bands/band_bldsk" {
                assert_eq!(def_s["total_hp"], 30);
                assert_eq!(exp_s["total_hp"], 30);
            } else if entry_rel == "bonds/yanShip" {
                assert_eq!(def_s["desc"], "炎新版描述");
                assert_eq!(exp_s["desc"], "炎新版描述");
            }
        }

        // Cross-version differences & strict relation isolation (V3_1 lacks equip_c; V3_1_1 resolves equip_c)
        let v1_stage = call(
            &app,
            "get_mode_entry",
            json!({"path": "/stronghold_protocol/act3autochess/versions/V3_1/stages/act3autochess_m01"}),
        )
        .await;
        assert_eq!(structured(&v1_stage)["weight"], 40);
        assert_eq!(structured(&v1_stage)["modes"][0]["name"], "初版模式");
        assert_eq!(
            structured(&v1_stage)["subtitle"],
            "卫戍协议:规程 (act3autochess · V3_1)"
        );

        let v1_band = call(
            &app,
            "get_mode_entry",
            json!({"path": "/stronghold_protocol/act3autochess/versions/V3_1/bands/band_bldsk"}),
        )
        .await;
        assert_eq!(structured(&v1_band)["total_hp"], 25);

        let v1_trap = call(
            &app,
            "get_mode_entry",
            json!({"path": "/stronghold_protocol/act3autochess/versions/V3_1/traps/equip_a"}),
        )
        .await;
        let v1_fuse = structured(&v1_trap)["links"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["relation"] == "fuse_result")
            .unwrap();
        assert_eq!(v1_fuse["target_id"], "equip_c");
        assert!(
            v1_fuse.get("target").is_none(),
            "V3_1 must not resolve V3_1_1-only equip_c"
        );

        let v2_trap = call(
            &app,
            "get_mode_entry",
            json!({"path": "/stronghold_protocol/act3autochess/versions/V3_1_1/traps/equip_a"}),
        )
        .await;
        let v2_fuse = structured(&v2_trap)["links"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["relation"] == "fuse_result")
            .unwrap();
        assert_eq!(
            v2_fuse["target"]["args"]["path"],
            "/stronghold_protocol/act3autochess/versions/V3_1_1/traps/equip_c"
        );

        // Bidirectional links stay closed inside their own view (default, V3_1, V3_1_1)
        for (base_prefix, should_contain_versions) in [
            ("/stronghold_protocol/act3autochess", false),
            ("/stronghold_protocol/act3autochess/versions/V3_1", true),
            ("/stronghold_protocol/act3autochess/versions/V3_1_1", true),
        ] {
            for rel in [
                "operators/shop_a",
                "bonds/yanShip",
                "garrisons/garrison_a",
                "traps/equip_a",
            ] {
                let entry_path = format!("{base_prefix}/{rel}");
                let res = call(&app, "get_mode_entry", json!({"path": entry_path})).await;
                let links = structured(&res)["links"].as_array().unwrap();
                let internal: Vec<_> = links
                    .iter()
                    .filter(|l| l["target"]["tool"] == "get_mode_entry")
                    .collect();
                assert!(
                    !internal.is_empty(),
                    "{entry_path} should have internal mode links"
                );
                for link in internal {
                    let target_path = link["target"]["args"]["path"].as_str().unwrap();
                    assert!(
                        target_path.starts_with(&format!("{base_prefix}/")),
                        "{entry_path} leaked link to {target_path}"
                    );
                    assert_eq!(target_path.contains("/versions/"), should_contain_versions);
                    let target = call(&app, "get_mode_entry", json!({"path": target_path})).await;
                    assert_eq!(structured(&target)["path"], target_path);
                }
            }
        }

        // Single-version / 2 -> 1 reduction keeps versions/V3_1_1 intact!
        let app_one = fixture_one.app(backend);
        let one_dirs = call(
            &app_one,
            "list_modes",
            json!({"path": "/stronghold_protocol/act3autochess"}),
        )
        .await;
        let one_versions_dir = structured(&one_dirs)["items"]
            .as_array()
            .unwrap()
            .last()
            .unwrap();
        assert_eq!(
            one_versions_dir["path"],
            "/stronghold_protocol/act3autochess/versions"
        );
        assert_eq!(one_versions_dir["count"], 1);
        assert_eq!(
            one_versions_dir["subtitle"],
            "共 1 个版本，默认 V3_1_1。将本目录路径作为 search 的 path_prefix 可跨版本搜索。"
        );
        let kept = call(
            &app_one,
            "get_mode_entry",
            json!({"path": "/stronghold_protocol/act3autochess/versions/V3_1_1/stages/act3autochess_m01"}),
        )
        .await;
        assert_eq!(structured(&kept)["weight"], 50);
        let dropped = call(
            &app_one,
            "get_mode_entry",
            json!({"path": "/stronghold_protocol/act3autochess/versions/V3_1/stages/act3autochess_m01"}),
        )
        .await;
        assert!(content(&dropped).contains("未找到玩法路径"));
    }
}

#[tokio::test]
async fn stronghold_versions_numeric_order_prefix_isolation_dedup_and_channels() {
    let v3_1 = version_payload(10, "一版模式", "炎一版", 21, false);
    let v3_2 = version_payload(20, "二版模式", "炎二版", 22, false);
    let v3_10 = version_payload(100, "十版模式", "炎十版", 30, true);
    let source = stronghold_version_fixture(
        json!({
            "V3_10": v3_10,
            "V3_2": v3_2,
            "V3_1": v3_1
        }),
        json!({}),
    );
    let fixture = Fixture::new(
        &[
            (ROGUE_TABLE, &roguelike().to_string()),
            (ACTIVITY_TABLE, &source.to_string()),
        ],
        &[],
    );

    for backend in BACKENDS {
        let app = fixture.app(backend);

        // Numeric ascending order in versions/ (V3_1 < V3_2 < V3_10, NOT lexicographic V3_10 before V3_2)
        let listed = call(
            &app,
            "list_modes",
            json!({"path": "/stronghold_protocol/act3autochess/versions"}),
        )
        .await;
        assert_eq!(
            paths(&structured(&listed)["items"]),
            [
                "/stronghold_protocol/act3autochess/versions/V3_1",
                "/stronghold_protocol/act3autochess/versions/V3_2",
                "/stronghold_protocol/act3autochess/versions/V3_10",
            ]
        );
        // Pagination preserves numeric order
        let page1 = call(
            &app,
            "list_modes",
            json!({"path": "/stronghold_protocol/act3autochess/versions", "limit": 2, "offset": 0}),
        )
        .await;
        assert_eq!(structured(&page1)["has_more"], true);
        assert_eq!(
            paths(&structured(&page1)["items"]),
            [
                "/stronghold_protocol/act3autochess/versions/V3_1",
                "/stronghold_protocol/act3autochess/versions/V3_2",
            ]
        );
        let page2 = call(
            &app,
            "list_modes",
            json!({"path": "/stronghold_protocol/act3autochess/versions", "limit": 2, "offset": 2}),
        )
        .await;
        assert_eq!(structured(&page2)["has_more"], false);
        assert_eq!(
            paths(&structured(&page2)["items"]),
            ["/stronghold_protocol/act3autochess/versions/V3_10"]
        );

        // Default view follows highest semantic version (V3_10)
        let def_stage = call(
            &app,
            "get_mode_entry",
            json!({"path": "/stronghold_protocol/act3autochess/stages/act3autochess_m01"}),
        )
        .await;
        assert_eq!(structured(&def_stage)["weight"], 100);

        // Default searches are deduplicated (zero duplicates across all default prefixes)
        for prefix in [
            None,
            Some(""),
            Some("/"),
            Some("/stronghold_protocol"),
            Some("/stronghold_protocol/act3autochess"),
            Some("/stronghold_protocol/act3autochess/"),
            Some("/stronghold_protocol/act3autochess/stages"),
        ] {
            let mut args = json!({"scope": "modes", "pattern": "act3autochess_m01"});
            if let Some(p) = prefix {
                args["path_prefix"] = json!(p);
            }
            let res = call(&app, "search", args).await;
            let data = structured(&res);
            assert_eq!(data["total"], 1, "{backend}: prefix={prefix:?}");
            assert_eq!(
                paths(&data["results"]),
                ["/stronghold_protocol/act3autochess/stages/act3autochess_m01"]
            );
            assert_eq!(data["results"][0]["topic"], "卫戍协议:规程 (act3autochess)");
        }

        // Old-version-only text does NOT appear in default search
        let old_in_default = call(
            &app,
            "search",
            json!({"scope": "modes", "pattern": "一版模式", "path_prefix": "/stronghold_protocol/act3autochess"}),
        )
        .await;
        assert_eq!(structured(&old_in_default)["total"], 0);

        // Explicit versions/ prefix searches ALL versions (including latest) in numeric order
        for prefix in [
            "/stronghold_protocol/act3autochess/versions",
            "/stronghold_protocol/act3autochess/versions/",
            "stronghold_protocol/act3autochess/versions/",
        ] {
            let all_v = call(
                &app,
                "search",
                json!({"scope": "modes", "pattern": "act3autochess_m01", "path_prefix": prefix}),
            )
            .await;
            let data = structured(&all_v);
            assert_eq!(data["total"], 3, "{backend}: prefix={prefix}");
            assert_eq!(
                paths(&data["results"]),
                [
                    "/stronghold_protocol/act3autochess/versions/V3_1/stages/act3autochess_m01",
                    "/stronghold_protocol/act3autochess/versions/V3_2/stages/act3autochess_m01",
                    "/stronghold_protocol/act3autochess/versions/V3_10/stages/act3autochess_m01",
                ]
            );
            assert_eq!(
                data["results"][0]["topic"],
                "卫戍协议:规程 (act3autochess · V3_1)"
            );
            assert_eq!(
                data["results"][1]["topic"],
                "卫戍协议:规程 (act3autochess · V3_2)"
            );
            assert_eq!(
                data["results"][2]["topic"],
                "卫戍协议:规程 (act3autochess · V3_10)"
            );
        }

        // Prefix isolation: V3_1 must NOT match V3_10!
        for prefix in [
            "/stronghold_protocol/act3autochess/versions/V3_1",
            "/stronghold_protocol/act3autochess/versions/V3_1/",
            "/stronghold_protocol/act3autochess/versions/V3_1/stages",
        ] {
            let only_v1 = call(
                &app,
                "search",
                json!({"scope": "modes", "pattern": "act3autochess_m01", "path_prefix": prefix}),
            )
            .await;
            assert_eq!(structured(&only_v1)["total"], 1);
            assert_eq!(
                paths(&structured(&only_v1)["results"]),
                ["/stronghold_protocol/act3autochess/versions/V3_1/stages/act3autochess_m01"]
            );
        }

        // max_results=1 filters before truncation on both default and explicit version searches
        let max_def = call(
            &app,
            "search",
            json!({
                "scope": "modes",
                "pattern": "act3autochess_m01",
                "path_prefix": "/stronghold_protocol/act3autochess",
                "max_results": 1
            }),
        )
        .await;
        assert_eq!(structured(&max_def)["total"], 1);
        assert_eq!(
            paths(&structured(&max_def)["results"]),
            ["/stronghold_protocol/act3autochess/stages/act3autochess_m01"]
        );

        let max_ver = call(
            &app,
            "search",
            json!({
                "scope": "modes",
                "pattern": "act3autochess_m01",
                "path_prefix": "/stronghold_protocol/act3autochess/versions",
                "max_results": 1
            }),
        )
        .await;
        assert_eq!(structured(&max_ver)["total"], 1);
        assert_eq!(
            paths(&structured(&max_ver)["results"]),
            ["/stronghold_protocol/act3autochess/versions/V3_1/stages/act3autochess_m01"]
        );

        // Non-first version with max_results=1 proves prefix filtering runs before truncation
        let max_ver_second = call(
            &app,
            "search",
            json!({
                "scope": "modes",
                "pattern": "act3autochess_m01",
                "path_prefix": "/stronghold_protocol/act3autochess/versions/V3_2",
                "max_results": 1
            }),
        )
        .await;
        assert_eq!(structured(&max_ver_second)["total"], 1);
        assert_eq!(
            paths(&structured(&max_ver_second)["results"]),
            ["/stronghold_protocol/act3autochess/versions/V3_2/stages/act3autochess_m01"]
        );

        // Output channels (content, structured, both) preserve version identity
        let list_outcome = dispatch(
            &app,
            "list_modes",
            json!({"path": "/stronghold_protocol/act3autochess/versions"}),
        )
        .await;
        let lc = list_outcome.render(OutputChannel::Content);
        assert!(lc.get("structuredContent").is_none());
        assert!(content(&lc).contains("V3_10"));
        let ls = list_outcome.render(OutputChannel::Structured);
        assert_eq!(
            content(&ls),
            "（结构化结果共 3 条，详见 structuredContent）"
        );
        assert_eq!(
            paths(&structured(&ls)["items"]),
            [
                "/stronghold_protocol/act3autochess/versions/V3_1",
                "/stronghold_protocol/act3autochess/versions/V3_2",
                "/stronghold_protocol/act3autochess/versions/V3_10",
            ]
        );
        let lb = list_outcome.render(OutputChannel::Both);
        assert!(content(&lb).contains("V3_10"));
        assert_eq!(structured(&lb)["total"], 3);

        let entry_outcome = dispatch(
            &app,
            "get_mode_entry",
            json!({"path": "/stronghold_protocol/act3autochess/versions/V3_2/stages/act3autochess_m01"}),
        )
        .await;
        let c_only = entry_outcome.render(OutputChannel::Content);
        assert!(c_only.get("structuredContent").is_none());
        assert!(content(&c_only).contains("卫戍协议:规程 (act3autochess · V3_2)"));
        let s_only = entry_outcome.render(OutputChannel::Structured);
        assert!(content(&s_only).contains("详见 structuredContent"));
        assert_eq!(
            structured(&s_only)["subtitle"],
            "卫戍协议:规程 (act3autochess · V3_2)"
        );
        let both = entry_outcome.render(OutputChannel::Both);
        assert!(content(&both).contains("卫戍协议:规程 (act3autochess · V3_2)"));
        assert_eq!(
            structured(&both)["subtitle"],
            "卫戍协议:规程 (act3autochess · V3_2)"
        );

        let search_outcome = dispatch(
            &app,
            "search",
            json!({
                "scope": "modes",
                "pattern": "V3_2.*act3autochess_m01",
                "path_prefix": "/stronghold_protocol/act3autochess/versions"
            }),
        )
        .await;
        let sc = search_outcome.render(OutputChannel::Content);
        assert!(sc.get("structuredContent").is_none());
        assert!(content(&sc).contains("卫戍协议:规程 (act3autochess · V3_2)"));
        let ss = search_outcome.render(OutputChannel::Structured);
        assert_eq!(
            content(&ss),
            "（结构化结果共 1 条，详见 structuredContent）"
        );
        assert_eq!(
            structured(&ss)["results"][0]["topic"],
            "卫戍协议:规程 (act3autochess · V3_2)"
        );
        let sb = search_outcome.render(OutputChannel::Both);
        assert!(content(&sb).contains("卫戍协议:规程 (act3autochess · V3_2)"));
        assert_eq!(
            structured(&sb)["results"][0]["topic"],
            "卫戍协议:规程 (act3autochess · V3_2)"
        );

        // Dir vs entry and invalid path errors under versions/
        for dir_path in [
            "/stronghold_protocol/act3autochess/versions",
            "/stronghold_protocol/act3autochess/versions/V3_1",
            "/stronghold_protocol/act3autochess/versions/V3_1/stages",
        ] {
            let as_entry = call(&app, "get_mode_entry", json!({"path": dir_path})).await;
            assert!(
                content(&as_entry).contains("请使用 list_modes"),
                "{dir_path}"
            );
        }
        let leaf_as_dir = call(
            &app,
            "list_modes",
            json!({"path": "/stronghold_protocol/act3autochess/versions/V3_1/stages/act3autochess_m01"}),
        )
        .await;
        assert!(content(&leaf_as_dir).contains("请使用 get_mode_entry"));
        for bad_path in [
            "/stronghold_protocol/act3autochess/versions/../stages",
            "/stronghold_protocol/act3autochess/versions//V3_1",
            "/stronghold_protocol/act3autochess/versions/V3_1/stages/act3autochess_m01/extra",
            "/stronghold_protocol/act3autochess/versions/V9_9",
        ] {
            let res = call(&app, "list_modes", json!({"path": bad_path})).await;
            assert!(
                content(&res).contains("玩法路径无效") || content(&res).contains("未找到玩法路径"),
                "{bad_path}: {}",
                content(&res)
            );
        }
    }
}

#[tokio::test]
async fn stronghold_override_empty_collections_and_mismatched_version_metadata() {
    let table = json!({
        "basicInfo": {
            "act_override": {"name": "卫戍协议:覆盖"},
            "act_keep_legacy": {"name": "卫戍协议:旧版"},
            "act_empty_version": {"name": "卫戍协议:空版本"}
        },
        "autoChessData": {
            "versionInfoDict": {
                "V3_1": {"versionId": "V3_1", "activityId": "wrong_act", "seasonName": "错误活动", "startTime": 1, "endTime": 2},
                "V3_2": {"versionId": "V3_9", "activityId": "act_override", "seasonName": "错误版本", "startTime": 3, "endTime": 4},
                "custom-beta": {"versionId": null, "activityId": "act_override", "seasonName": "空版本字段", "startTime": 5, "endTime": 6}
            }
        },
        "activity": {
            "AUTOCHESS_SEASON": {
                "act_override": {
                    "stageDatasDict": {"legacy_m01": {"weight": 1, "mode": []}}
                },
                "act_keep_legacy": {
                    "stageDatasDict": {"keep_m01": {"weight": 2, "mode": []}}
                }
            },
            "AUTOCHESS": {
                "act_override": {
                    "V3_1": {"stageDatasDict": {"v1_m01": {"weight": 11, "mode": []}}},
                    "V3_2": {"stageDatasDict": {"v2_m01": {"weight": 22, "mode": []}}},
                    "custom-beta": {}
                },
                "act_keep_legacy": {},
                "act_empty_map": {},
                "act_empty_version": {
                    "V1_0": {}
                }
            }
        }
    });
    let fixture = Fixture::new(&[(ACTIVITY_TABLE, &table.to_string())], &[]);

    for backend in BACKENDS {
        let app = fixture.app(backend);
        let seasons = call(&app, "list_modes", json!({"path": "/stronghold_protocol"})).await;
        // act_empty_map is silently omitted (never fabricates a version)
        assert_eq!(
            paths(&structured(&seasons)["items"]),
            [
                "/stronghold_protocol/act_empty_version",
                "/stronghold_protocol/act_keep_legacy",
                "/stronghold_protocol/act_override",
            ]
        );

        // Non-empty AUTOCHESS overrides AUTOCHESS_SEASON for act_override
        let overridden = call(
            &app,
            "get_mode_entry",
            json!({"path": "/stronghold_protocol/act_override/stages/v2_m01"}),
        )
        .await;
        assert_eq!(structured(&overridden)["weight"], 22);
        let legacy_gone = call(
            &app,
            "get_mode_entry",
            json!({"path": "/stronghold_protocol/act_override/stages/legacy_m01"}),
        )
        .await;
        assert!(content(&legacy_gone).contains("未找到玩法路径"));

        // Mismatched versionInfoDict metadata is ignored (no leaked seasonName or Unix timestamps)
        let override_summary = structured(&seasons)["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["path"] == "/stronghold_protocol/act_override")
            .unwrap();
        assert_eq!(override_summary["subtitle"], "V3_2");
        let override_versions = call(
            &app,
            "list_modes",
            json!({"path": "/stronghold_protocol/act_override/versions"}),
        )
        .await;
        let v_items = structured(&override_versions)["items"].as_array().unwrap();
        // Valid non-standard key `custom-beta` is accepted and has empty categories
        assert_eq!(v_items.len(), 3);
        let beta = v_items.iter().find(|i| i["name"] == "custom-beta").unwrap();
        assert!(beta.get("subtitle").is_none());
        assert_eq!(beta["count"], 0);
        let v1 = v_items.iter().find(|i| i["name"] == "V3_1").unwrap();
        assert!(v1.get("subtitle").is_none());
        let v2 = v_items.iter().find(|i| i["name"] == "V3_2").unwrap();
        assert_eq!(v2["subtitle"], "默认");

        // Empty AUTOCHESS[act_keep_legacy] does NOT overwrite AUTOCHESS_SEASON[act_keep_legacy]
        let kept = call(
            &app,
            "get_mode_entry",
            json!({"path": "/stronghold_protocol/act_keep_legacy/stages/keep_m01"}),
        )
        .await;
        assert_eq!(structured(&kept)["weight"], 2);
        let no_versions = call(
            &app,
            "list_modes",
            json!({"path": "/stronghold_protocol/act_keep_legacy/versions"}),
        )
        .await;
        assert!(content(&no_versions).contains("未找到玩法路径"));

        // Valid empty version skips all empty categories and keeps only versions/
        let empty_season = call(
            &app,
            "list_modes",
            json!({"path": "/stronghold_protocol/act_empty_version"}),
        )
        .await;
        assert_eq!(
            paths(&structured(&empty_season)["items"]),
            ["/stronghold_protocol/act_empty_version/versions"]
        );
        let empty_v1 = call(
            &app,
            "list_modes",
            json!({"path": "/stronghold_protocol/act_empty_version/versions/V1_0"}),
        )
        .await;
        assert_eq!(structured(&empty_v1)["items"], json!([]));
    }
}

#[tokio::test]
async fn stronghold_corrupt_or_invalid_version_isolates_fault_from_healthy_provider() {
    let corrupt_payload = json!({
        "activity": {
            "AUTOCHESS": {
                "act3autochess": {
                    "V3_1": {"stageDatasDict": []},
                    "V3_1_1": {"stageDatasDict": {"m01": {"weight": 50, "mode": []}}}
                }
            }
        }
    });
    let invalid_version_id = json!({
        "activity": {
            "AUTOCHESS": {
                "act3autochess": {
                    "../evil": {"stageDatasDict": {"m01": {"weight": 10, "mode": []}}},
                    "V3_1_1": {"stageDatasDict": {"m01": {"weight": 50, "mode": []}}}
                }
            }
        }
    });

    for (source, expected_err) in [
        (corrupt_payload, "JSON parse failure"),
        (invalid_version_id, "包含无效 ID"),
    ] {
        let fixture = Fixture::new(
            &[
                (ROGUE_TABLE, &roguelike().to_string()),
                (ACTIVITY_TABLE, &source.to_string()),
            ],
            &[],
        );
        for backend in BACKENDS {
            let app = fixture.app(backend);
            assert_stronghold_fault(&app, expected_err).await;
        }
    }
}

async fn assert_stronghold_fault(app: &AppHandle, expected_err: &str) {
    // Root listing keeps healthy Integrated Strategies provider and exposes warning
    let root = call(app, "list_modes", json!({})).await;
    assert!(content(&root).contains("警告"));
    assert_eq!(
        paths(&structured(&root)["items"]),
        ["/integrated_strategies"]
    );
    let errors = structured(&root)["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0]["path"], "/stronghold_protocol");
    assert!(errors[0]["message"]
        .as_str()
        .unwrap()
        .contains(expected_err));

    let healthy = call(app, "list_modes", json!({"path":"/integrated_strategies"})).await;
    assert!(structured(&healthy)["total"].as_u64().unwrap() > 0);

    // Global search still returns healthy provider results + warning
    let global_search = call(
        app,
        "search",
        json!({"scope": "modes", "pattern": "残破合影"}),
    )
    .await;
    assert_eq!(structured(&global_search)["total"], 2);
    assert!(content(&global_search).contains("警告"));
    assert_eq!(structured(&global_search)["errors"], json!(errors));

    // Direct access to broken stronghold mount or its versions returns explicit error
    for (tool, args) in [
        ("list_modes", json!({"path": "/stronghold_protocol"})),
        (
            "list_modes",
            json!({"path": "/stronghold_protocol/act3autochess/versions"}),
        ),
        (
            "get_mode_entry",
            json!({"path": "/stronghold_protocol/act3autochess/versions/V3_1_1/stages/m01"}),
        ),
        (
            "search",
            json!({"scope": "modes", "path_prefix": "/stronghold_protocol/act3autochess/versions", "pattern": "m01"}),
        ),
    ] {
        let direct = call(app, tool, args).await;
        assert!(direct.get("structuredContent").is_none());
        assert!(
            content(&direct).contains(expected_err),
            "{tool}: {}",
            content(&direct)
        );
    }
}

fn archive(seasons: Value) -> String {
    json!({"schemaVersion":"prts-mcp-stronghold-archive/v1", "seasons":seasons}).to_string()
}

fn provenance() -> Value {
    json!({
        "releaseTag":"datarev-test-r1", "versionId":"test", "publicationRevision":1,
        "activityTableSha256":"a".repeat(64), "firstCaptured":"2026-01-01", "lastVerified":"2026-01-02"
    })
}

fn scoped_metadata(version: &str, label: &str) -> Value {
    json!({
        "versionInfoDict":{(version):{"activityId":"act3autochess","versionId":version,"seasonName":label}},
        "bandDataDict":{"band_bldsk":{"bandName":label}},
        "bossInfoDict":{"boss_1":{"enemyId":format!("combat_{label}"),"handbookEnemyId":format!("enemy_{label}")}}
    })
}

fn historical_season(season: &str) -> Value {
    let table = stronghold_categories();
    json!({
        "kind":"AUTOCHESS_SEASON", "source":provenance(),
        "basicInfo":table["basicInfo"][season],
        "autoChessData":scoped_metadata("legacy", season),
        "season":table["activity"]["AUTOCHESS_SEASON"][season]
    })
}

fn historical_version(version: &str, label: &str, weight: i64) -> Value {
    json!({
        "source":provenance(), "autoChessData":scoped_metadata(version, label),
        "payload":{
            "stageDatasDict":{"shared_stage":{"weight":weight}},
            "bandDataListDict":{"band_bldsk":{}},
            "bossInfoDict":{"boss_1":{}}
        }
    })
}

fn historical_versions(versions: Value) -> Value {
    json!({"kind":"AUTOCHESS","basicInfo":{"name":"归档赛季"},"versions":versions})
}

async fn stronghold_dirs(app: &AppHandle, suffix: &str) -> Value {
    let listing = call(
        app,
        "list_modes",
        json!({"path":format!("/stronghold_protocol{suffix}")}),
    )
    .await;
    structured(&listing)["items"].clone()
}

#[tokio::test]
async fn stronghold_archive_coexists_with_live_seasons_and_preserves_old_packs() {
    let live = json!({
        "basicInfo":{"act3autochess":{"name":"规程"},"act1autochess":{"name":"过期名称"}},
        "autoChessData":scoped_metadata("V3_1_1","live"),
        "activity":{"AUTOCHESS":{
            "act1vautochess":{"V1":{}},
            "act3autochess":{
                "V3_1":version_payload(10,"初版","初版炎",21,false),
                "V3_1_1":version_payload(20,"新版","新版炎",22,true)
            }
        }}
    })
    .to_string();
    let old = Fixture::new(&[(ACTIVITY_TABLE, &live)], &[]);
    let history = archive(json!({
        "act1autochess":historical_season("act1autochess"),
        "act2autochess":historical_season("act2autochess")
    }));
    let fixture = Fixture::new(
        &[
            (ACTIVITY_TABLE, &live),
            (STRONGHOLD_ARCHIVE, &history),
            (
                CHARACTER_TABLE,
                r#"{"char_test":{"name":"见行者","displayNumber":"LT01"}}"#,
            ),
            (
                STAGE_TABLE,
                r#"{"stages":{"act1autochess_m01":{"name":"测试关卡"}}}"#,
            ),
            (
                "enemy_handbook_table.json",
                r#"{"enemyData":{"enemy_act1autochess":{"enemyId":"enemy_act1autochess","name":"现存首领"}}}"#,
            ),
        ],
        &[],
    );

    for (before, app) in old.apps_with_bundle().zip(fixture.apps_with_bundle()) {
        let old_seasons = stronghold_dirs(&before, "").await;
        assert_eq!(paths(&old_seasons), ["/stronghold_protocol/act3autochess"]);
        let seasons = stronghold_dirs(&app, "").await;
        assert_eq!(
            paths(&seasons),
            [
                "/stronghold_protocol/act1autochess",
                "/stronghold_protocol/act2autochess",
                "/stronghold_protocol/act3autochess"
            ]
        );
        assert_eq!(seasons[2], old_seasons[0]);
        let versions = stronghold_dirs(&app, "/act3autochess/versions").await;
        assert_eq!(
            versions,
            stronghold_dirs(&before, "/act3autochess/versions").await
        );
        assert_eq!(
            paths(&versions),
            [
                "/stronghold_protocol/act3autochess/versions/V3_1",
                "/stronghold_protocol/act3autochess/versions/V3_1_1"
            ]
        );
        let search = call(
            &app,
            "search",
            json!({"scope":"modes","pattern":"act1autochess_m01"}),
        )
        .await;
        let hits = &structured(&search)["results"];
        assert_eq!(hits.as_array().unwrap().len(), 2);
        for (index, (season, weight)) in [("act1autochess", 60), ("act2autochess", 50)]
            .into_iter()
            .enumerate()
        {
            let dirs = stronghold_dirs(&app, &format!("/{season}")).await;
            assert_eq!(paths(&dirs).len(), 9);
            assert!(!paths(&dirs).iter().any(|p| p.ends_with("/versions")));
            assert_eq!(hits[index]["topic"], format!("卫戍协议:盟约 ({season})"));
            let stage = stronghold_entry(&app, season, "stages/act1autochess_m01").await;
            assert_eq!(structured(&stage)["path"], hits[index]["path"]);
            assert_eq!(structured(&stage)["weight"], weight);
            assert_eq!(
                structured(&stage)["links"][0]["target"]["tool"],
                "get_stage_info"
            );
            let band = stronghold_entry(&app, season, "bands/band_bldsk").await;
            assert_eq!(structured(&band)["band_name"], season);
        }
        for (entry, tool) in [
            ("operators/shop_a", "get_operator_basic_info"),
            ("bosses/boss_1", "get_enemy_info"),
        ] {
            let detail = stronghold_entry(&app, "act1autochess", entry).await;
            assert_eq!(structured(&detail)["links"][0]["target"]["tool"], tool);
        }
        for (season, entry, name, id) in [
            (
                "act1autochess",
                "operators/shop_missing",
                "char_missing",
                "char_missing",
            ),
            (
                "act1autochess",
                "stages/act1autochess_m02",
                "act1autochess_m02",
                "act1autochess_m02",
            ),
            (
                "act2autochess",
                "bosses/boss_1",
                "boss_1",
                "enemy_act2autochess",
            ),
        ] {
            let detail = stronghold_entry(&app, season, entry).await;
            let row = structured(&detail);
            assert_eq!(row["name"], name);
            assert_eq!(row["links"][0]["target_id"], id);
            assert!(row["links"][0].get("target").is_none());
        }
    }
}

#[tokio::test]
async fn stronghold_archive_live_precedence_and_scoped_version_metadata() {
    let mut live = stronghold_version_fixture(
        json!({"V3_2":historical_version("V3_2","live",20)["payload"]}),
        scoped_metadata("V3_2", "live"),
    );
    // A matching live version row must not override an archived version's own metadata.
    live["autoChessData"]["versionInfoDict"]["V3_1"] =
        scoped_metadata("V3_1", "stale")["versionInfoDict"]["V3_1"].take();
    live["activity"]["AUTOCHESS"]["act4autochess"] = json!({"V4_1":{"modeDataDict":{"live":{}}}});
    let mut sparse = historical_version("V3_1_1", "unused", 11);
    sparse["autoChessData"] = json!({});
    live["autoChessData"]["versionInfoDict"]["V3_1_1"] =
        scoped_metadata("V3_1_1", "stale")["versionInfoDict"]["V3_1_1"].take();
    let history = archive(json!({
        "act1autochess":historical_season("act2autochess"),
        "act2autochess":historical_versions(json!({"V2_1":historical_version("V2_1","ignored",99)})),
        "act3autochess":historical_versions(json!({
            "V3_1":historical_version("V3_1","retired",10),
            "V3_1_1":sparse,
            "V3_2":historical_version("V3_2","ignored",99),
            "V3_10":historical_version("V3_10","latest",100)
        })),
        "act4autochess":historical_season("act1autochess")
    }));
    let fixture = Fixture::new(
        &[
            (ACTIVITY_TABLE, &live.to_string()),
            (STRONGHOLD_ARCHIVE, &history),
        ],
        &[],
    );
    for app in fixture.apps_with_bundle() {
        for (id, weight) in [("act1autochess", 60), ("act2autochess", 50)] {
            let stage = stronghold_entry(&app, id, "stages/act1autochess_m01").await;
            assert_eq!(structured(&stage)["weight"], weight);
            let dirs = stronghold_dirs(&app, &format!("/{id}")).await;
            assert_eq!(
                paths(&dirs),
                [
                    format!("/stronghold_protocol/{id}/modes"),
                    format!("/stronghold_protocol/{id}/stages")
                ]
            );
        }
        assert_eq!(
            paths(&stronghold_dirs(&app, "/act4autochess").await),
            [
                "/stronghold_protocol/act4autochess/modes",
                "/stronghold_protocol/act4autochess/versions"
            ]
        );
        let seasons = stronghold_dirs(&app, "").await;
        assert_eq!(seasons[2]["name"], "卫戍协议:规程 (act3autochess)");
        assert_eq!(seasons[2]["subtitle"], "V3_10 · latest");
        let versions = stronghold_dirs(&app, "/act3autochess/versions").await;
        assert_eq!(
            paths(&versions),
            [
                "/stronghold_protocol/act3autochess/versions/V3_1",
                "/stronghold_protocol/act3autochess/versions/V3_1_1",
                "/stronghold_protocol/act3autochess/versions/V3_2",
                "/stronghold_protocol/act3autochess/versions/V3_10"
            ]
        );
        assert_eq!(versions[0]["subtitle"], "retired");
        assert!(versions[1].get("subtitle").is_none());
        assert_eq!(versions[2]["subtitle"], "live");
        assert_eq!(versions[3]["subtitle"], "默认 · latest");
        let sparse = "act3autochess/versions/V3_1_1";
        let band = stronghold_entry(&app, sparse, "bands/band_bldsk").await;
        assert!(structured(&band)["band_name"].is_null());
        let boss = stronghold_entry(&app, sparse, "bosses/boss_1").await;
        assert!(structured(&boss)["enemy_id"].is_null());
        assert_eq!(structured(&boss)["links"], json!([]));
        for (path, label, weight) in [
            ("act3autochess/versions/V3_1", "retired", 10),
            ("act3autochess/versions/V3_2", "live", 20),
            ("act3autochess/versions/V3_10", "latest", 100),
            ("act3autochess", "latest", 100),
        ] {
            let stage = stronghold_entry(&app, path, "stages/shared_stage").await;
            assert_eq!(structured(&stage)["weight"], weight);
            let band = stronghold_entry(&app, path, "bands/band_bldsk").await;
            assert_eq!(structured(&band)["band_name"], label);
            let boss = stronghold_entry(&app, path, "bosses/boss_1").await;
            assert_eq!(structured(&boss)["enemy_id"], format!("combat_{label}"));
            assert_eq!(
                structured(&boss)["links"][0]["target_id"],
                format!("enemy_{label}")
            );
        }
        let default = call(
            &app,
            "search",
            json!({"scope":"modes","pattern":"shared_stage"}),
        )
        .await;
        assert_eq!(
            paths(&structured(&default)["results"]),
            ["/stronghold_protocol/act3autochess/stages/shared_stage"]
        );
        let prefix = "/stronghold_protocol/act3autochess/versions";
        let explicit = call(
            &app,
            "search",
            json!({"scope":"modes","pattern":"shared_stage","path_prefix":prefix}),
        )
        .await;
        assert_eq!(
            paths(&structured(&explicit)["results"]),
            ["V3_1", "V3_1_1", "V3_2", "V3_10"]
                .map(|version| format!("{prefix}/{version}/stages/shared_stage"))
        );
        let retired = call(
            &app,
            "search",
            json!({"scope":"modes","pattern":"retired","path_prefix":format!("{prefix}/V3_1/bands")}),
        ).await;
        assert_eq!(structured(&retired)["total"], 1);
        assert_eq!(
            structured(&retired)["results"][0]["topic"],
            "卫戍协议:规程 (act3autochess · V3_1)"
        );
    }
}

#[tokio::test]
async fn stronghold_archive_only_mounts_without_live_formal_seasons() {
    // Lookup-only keys are not VFS entry IDs.
    let mut legacy = historical_season("act1autochess");
    for field in [
        "charChessDataDict",
        "effectDescParamDataDict",
        "effectBuffInfoDataDict",
    ] {
        legacy["season"][field]["lookup/key"] = json!({});
    }
    let history = archive(json!({
        "act1autochess":legacy,
        "act3autochess":historical_versions(json!({"V3_1":historical_version("V3_1","retired",10)}))
    }));
    for live in [
        None,
        Some(json!({"activity":null})),
        Some(json!({
            "basicInfo":{"act3autochess":{"name":"孤立名称"}},
            "activity":{"AUTOCHESS":{"act3autochess":{}},"AUTOCHESS_SEASON":{"act1vautochess":{}}}
        })),
    ] {
        let live = live.map(|value| value.to_string());
        let mut excel = vec![(STRONGHOLD_ARCHIVE, history.as_str())];
        if let Some(table) = &live {
            excel.push((ACTIVITY_TABLE, table));
        }
        let fixture = Fixture::new(&excel, &[]);
        for app in fixture.apps_with_bundle() {
            let seasons = stronghold_dirs(&app, "").await;
            assert_eq!(
                paths(&seasons),
                [
                    "/stronghold_protocol/act1autochess",
                    "/stronghold_protocol/act3autochess"
                ]
            );
            assert_eq!(seasons[1]["name"], "归档赛季 (act3autochess)");
            assert_eq!(seasons[1]["subtitle"], "V3_1 · retired");
            for id in ["act3autochess", "act3autochess/versions/V3_1"] {
                let band = stronghold_entry(&app, id, "bands/band_bldsk").await;
                assert_eq!(structured(&band)["band_name"], "retired");
            }
        }
    }
}

#[tokio::test]
async fn stronghold_archive_validates_all_entry_ids_before_live_precedence() {
    let live = stronghold_version_fixture(json!({"V3_1":{}}), json!({})).to_string();
    let rogue = roguelike().to_string();
    for (season, version, field, bad_id) in [
        // Live whole season shadows the archived whole season.
        ("act1autochess", None, "stageDatasDict", "../invalid"),
        ("act1autochess", None, "bandDataListDict", ""),
        ("act1autochess", None, "bossInfoDict", "a/b"),
        // Live version shadows its archived duplicate.
        ("act3autochess", Some("V3_1"), "charShopChessDatas", ""),
        ("act3autochess", Some("V3_1"), "garrisonDataDict", ".."),
        ("act3autochess", Some("V3_1"), "bondInfoDict", "a/b"),
        // Incompatible kinds, in both directions.
        (
            "act2autochess",
            Some("V2_1"),
            "trapChessDataDict",
            "../invalid",
        ),
        ("act2autochess", Some("V2_1"), "effectInfoDataDict", "a\\b"),
        ("act3autochess", None, "modeDataDict", "."),
    ] {
        let mut row = if let Some(key) = version {
            historical_versions(json!({(key):historical_version(key, "retired", 10)}))
        } else {
            historical_season("act1autochess")
        };
        let payload = match version {
            Some(key) => &mut row["versions"][key]["payload"],
            None => &mut row["season"],
        };
        payload[field][bad_id] = json!({"weight":1});
        let history = archive(json!({(season):row}));
        let fixture = Fixture::new(
            &[
                (ACTIVITY_TABLE, &live),
                (ROGUE_TABLE, &rogue),
                (STRONGHOLD_ARCHIVE, &history),
            ],
            &[],
        );
        for app in fixture.apps_with_bundle() {
            assert_stronghold_fault(&app, &format!("包含无效 ID：{bad_id:?}")).await;
        }
    }
}

#[tokio::test]
async fn stronghold_archive_rejects_malformed_data_even_when_shadowed_by_live() {
    let legacy = historical_season("act1autochess");
    let version = historical_version("V3_1", "retired", 10);
    let versioned = historical_versions(json!({"V3_1":version}));
    let mut invalid = vec![
        "{".to_string(),
        r#"["prts-mcp-stronghold-archive/v1",{}]"#.to_string(),
        r#"{"schemaVersion":"prts-mcp-stronghold-archive/v1","seasons":[]}"#.to_string(),
        r#"{"schemaVersion":"v2","seasons":{}}"#.to_string(),
        archive(json!({"act1vautochess":legacy})),
        archive(json!({"../evil":legacy})),
        archive(json!({"act1autochess":historical_versions(json!({}))})),
        archive(json!({"act1autochess":historical_versions(json!({"../evil":version}))})),
    ];
    for field in ["kind", "season", "basicInfo", "autoChessData", "source"] {
        let mut row = legacy.clone();
        row.as_object_mut().unwrap().remove(field);
        invalid.push(archive(json!({"act1autochess":row})));
    }
    for field in ["payload", "autoChessData", "source"] {
        let mut row = versioned.clone();
        row["versions"]["V3_1"]
            .as_object_mut()
            .unwrap()
            .remove(field);
        invalid.push(archive(json!({"act3autochess":row})));
    }
    for (field, value) in [
        ("releaseTag", json!(null)),
        ("versionId", json!("")),
        ("activityTableSha256", json!(false)),
        ("firstCaptured", json!(123)),
        ("lastVerified", json!("   ")),
        ("publicationRevision", json!(0)),
        ("publicationRevision", json!(-1)),
        ("publicationRevision", json!("1")),
    ] {
        let mut row = versioned.clone();
        row["versions"]["V3_1"]["source"][field] = value;
        invalid.push(archive(json!({"act3autochess":row})));
    }
    for (field, value) in [
        ("kind", json!("UNKNOWN")),
        ("source", json!(null)),
        ("source", json!({"versionId":"incomplete"})),
        ("basicInfo", json!(["name"])),
        ("autoChessData", json!([{}, {}, {}])),
        ("season", json!([])),
    ] {
        let mut row = legacy.clone();
        row[field] = value;
        invalid.push(archive(json!({"act1autochess":row})));
    }
    let live = stronghold_version_fixture(json!({"V3_1":{}}), json!({})).to_string();
    let rogue = roguelike().to_string();
    for history in invalid {
        let fixture = Fixture::new(
            &[
                (ACTIVITY_TABLE, &live),
                (ROGUE_TABLE, &rogue),
                (STRONGHOLD_ARCHIVE, &history),
            ],
            &[],
        );
        for app in fixture.apps_with_bundle() {
            assert_stronghold_fault(&app, STRONGHOLD_ARCHIVE).await;
        }
    }
}
