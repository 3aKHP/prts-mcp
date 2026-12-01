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
            fs::write(fixture.excel_dir().join(name), contents).unwrap();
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
                            "INSERT INTO names VALUES ('character_table',?,?,?)",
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
                    "modeDataDict": {"mode_training_1": {"name":"入门协议"}}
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
    sami["monthSquad"] = json!({"key": {
        "id":"month_team_1","teamName":"探足","teamSubName":"雪原探索",
        "teamYear":"2023","teamMonth":"07","teamDes":"<b>踏足萨米</b>",
        "zoneId":"zone_1","chatId":"month_chat_rogue_3_1",
        "teamChars":[
            {"teamCharId":"char_248_mgllan"},{"teamCharId":"char_missing"},
            {"teamCharId":"char_unnamed"},{"teamCharId":"token_10001_test"}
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
        let search = call(
            &app,
            "search",
            json!({"scope":"modes","pattern":"IS#3.*月度小队.*探足.*month_team_1 踏足萨米"}),
        )
        .await;
        assert_eq!(paths(&structured(&search)["results"]), [PATH]);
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
                "token_10001_test"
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
        assert_eq!(links.len(), 6);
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
                "relation":"monthly_squad_chat","tier":"direct","target_id":CHAT,"label":"第 1 层通讯",
                "target":{"tool":"read_story","args":{"story_key":CHAT}}
            })
        );
        assert_eq!(
            links[5],
            json!({
                "relation":"monthly_squad_chat","tier":"direct","target_id":MISSING_CHAT,"label":"第 3 层通讯"
            })
        );

        let operator = call(
            &app,
            "get_operator_basic_info",
            links[0]["target"]["args"].clone(),
        )
        .await;
        assert_eq!(structured(&operator)["display_number"], "RL01");
        let story = call(&app, "read_story", links[4]["target"]["args"].clone()).await;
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

#[tokio::test]
async fn stronghold_handles_null_collections_and_empty_mode_metadata() {
    let mut source = stronghold();
    source["basicInfo"] = Value::Null;
    let seasons = &mut source["activity"]["AUTOCHESS_SEASON"];
    seasons["act1autochess"]["modeDataDict"] = Value::Null;
    seasons["act1autochess"]["stageDatasDict"]["act1autochess_m02"]["mode"] = json!([]);
    seasons["act2autochess"]["modeDataDict"]["mode_training_1"]["name"] = json!("");
    let fixture = Fixture::new(&[(ACTIVITY_TABLE, &source.to_string())], &[]);

    for backend in BACKENDS {
        let app = fixture.app(backend);
        let listing = call(&app, "list_modes", json!({"path":"/stronghold_protocol"})).await;
        assert_eq!(
            structured(&listing)["items"][0]["name"],
            "卫戍协议 (act1autochess)"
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
