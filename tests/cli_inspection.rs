#[path = "support/artwork.rs"]
mod artwork;

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("prts-inspect-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
    fn command(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_prtsctl"));
        c.env_clear()
            .env("HOME", &self.0)
            .env("USERPROFILE", &self.0)
            .env("APPDATA", &self.0)
            .env("XDG_CONFIG_HOME", &self.0)
            .env("XDG_DATA_HOME", self.0.join("data"));
        c
    }
    fn db(&self) -> PathBuf {
        let path = self.0.join("database/test.sqlite");
        fs::create_dir(path.parent().unwrap()).unwrap();
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(include_str!("../contracts/sqlite-schema-v1.sql"))
            .unwrap();
        for (key, value) in [
            ("sources_complete", "1"),
            ("derived_complete", "1"),
            ("contract", "prts-mcp-sqlite/v1"),
            ("index_version", "1"),
            ("language", "zh_CN"),
            ("source_version", "fixture"),
            ("publication_revision", "1"),
            ("excel_available", "1"),
        ] {
            db.execute("INSERT INTO meta VALUES(?1,?2)", [key, value])
                .unwrap();
        }
        drop(db);
        path
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(root: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for e in fs::read_dir(root).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(&p, out)
            } else {
                out.insert(p.clone(), fs::read(p).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, &mut out);
    out
}
fn json(output: &std::process::Output) -> serde_json::Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|e| panic!("{e}: {output:?}"))
}
#[test]
fn missing_default_data_is_observable_without_creating_directories() {
    let f = Fixture::new();
    let before = snapshot(&f.0);
    for cmd in [["data", "status"], ["doctor", "--output=text"]] {
        let o = f.command().args(cmd).output().unwrap();
        assert!(o.status.success(), "{o:?}");
    }
    assert_eq!(snapshot(&f.0), before);
    let o = f
        .command()
        .args(["data", "verify", "-o", "json"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(json(&o)["ok"], false);
    assert_eq!(snapshot(&f.0), before);
}
#[test]
fn sqlite_inspection_never_writes_admission_stamps_or_sidecars() {
    let f = Fixture::new();
    let db = f.db();
    let before = snapshot(&f.0);
    for cmd in ["status", "verify"] {
        let o = f
            .command()
            .env("PRTS_DATA_DB", &db)
            .args(["data", cmd, "-o", "json"])
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
        assert_eq!(json(&o)["available_backend"], "sqlite");
        assert_eq!(snapshot(&f.0), before);
    }
}
#[test]
fn empty_managed_database_does_not_hide_json_fallback_verification() {
    let f = Fixture::new();
    let path = f.db();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute("DELETE FROM meta WHERE key='excel_available'", [])
        .unwrap();
    drop(db);
    let root = path.parent().unwrap();
    fs::rename(&path, root.join("zh_CN.sqlite")).unwrap();
    let managed = || {
        let mut c = f.command();
        c.env("PRTS_DATA_DIR", root)
            .args(["data", "verify", "-o", "json"]);
        c
    };
    let out = managed().output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(json(&out)["available_backend"], "unavailable");
    assert_eq!(json(&out)["database_candidates"][0]["verified"], true);
    assert_eq!(json(&out)["database_candidates"][0]["usable"], false);
    // Explicit read-only databases retain the server's custom-data semantics.
    let out = managed()
        .env("PRTS_DATA_DB", root.join("zh_CN.sqlite"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(json(&out)["available_backend"], "sqlite");
    let bundle = f.0.join("bundle");
    fs::create_dir_all(bundle.join("storyjson")).unwrap();
    fs::write(bundle.join("storyjson/zh_CN.zip"), b"corrupt zip").unwrap();
    let before = snapshot(&f.0);
    let out = managed()
        .arg("--bundle-root")
        .arg(&bundle)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let report = json(&out);
    assert_eq!(report["available_backend"], "json");
    assert!(report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["name"] == "story" && c["status"] == "error"));
    assert_eq!(snapshot(&f.0), before);
}
#[test]
fn managed_database_digest_and_metadata_are_checked() {
    use sha2::Digest;
    let f = Fixture::new();
    let db = f.db();
    let root = db.parent().unwrap();
    let hash = format!("{:x}", sha2::Sha256::digest(fs::read(&db).unwrap()));
    let pointer = |version: &str, digest: &str| {
        format!("prts-mcp-active/v1\ntest.sqlite\n{version}\n1\n{digest}\n")
    };
    for (version, digest, success) in [
        ("fixture", hash.clone(), true),
        ("different", hash.clone(), false),
        ("fixture", "a".repeat(64), false),
    ] {
        fs::write(root.join("active"), pointer(version, &digest)).unwrap();
        let before = snapshot(&f.0);
        let o = f
            .command()
            .env("PRTS_DATA_BACKEND", "sqlite")
            .env("PRTS_DATA_DIR", root)
            .args(["data", "verify", "-o", "json"])
            .output()
            .unwrap();
        assert_eq!(o.status.success(), success, "{o:?}");
        assert_eq!(snapshot(&f.0), before);
    }
}
#[test]
fn corrupt_pointer_and_source_mismatch_are_not_hidden() {
    let f = Fixture::new();
    let db = f.db();
    let root = db.parent().unwrap();
    fs::write(root.join("active"), "bad pointer").unwrap();
    fs::write(
        root.join(".prts-data-source.json"),
        r#"{"schemaVersion":1,"repo":"another/source"}"#,
    )
    .unwrap();
    let before = snapshot(&f.0);
    let o = f
        .command()
        .env("PRTS_DATA_DIR", root)
        .args(["doctor", "-o", "json"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(json(&o)["ok"], false);
    assert_eq!(snapshot(&f.0), before);
}
#[test]
fn explicit_missing_database_is_a_doctor_error() {
    let f = Fixture::new();
    let o = f
        .command()
        .env("PRTS_DATA_DB", f.0.join("missing.sqlite"))
        .args(["doctor", "-o", "json"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(json(&o)["ok"], false);
}

#[test]
fn json_verification_uses_complete_required_file_set() {
    let f = Fixture::new();
    let game = f.0.join("game");
    let declarations: serde_json::Value =
        serde_json::from_str(include_str!("../contracts/data-declarations.json")).unwrap();
    for dataset in declarations["datasets"].as_array().unwrap().iter().take(2) {
        for name in dataset["requiredFiles"].as_array().unwrap() {
            let path = game.join(name.as_str().unwrap());
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "{}").unwrap();
        }
    }
    let story = f.0.join("story.zip");
    prts_mcp_rust::storage::write_zip_entries(
        &story,
        &[
            ("zh_CN/gamedata/excel/story_review_table.json", b"{}"),
            ("zh_CN/storyinfo.json", b"{}"),
        ],
    )
    .unwrap();
    let run = || {
        f.command()
            .env("GAMEDATA_PATH", &game)
            .env("STORYJSON_PATH", &story)
            .args(["data", "verify", "-o", "json"])
            .output()
            .unwrap()
    };
    let before = snapshot(&f.0);
    let o = run();
    assert!(o.status.success(), "{o:?}");
    assert_eq!(snapshot(&f.0), before);
    fs::write(
        game.join("zh_CN/gamedata/excel/skill_table.json"),
        "invalid json",
    )
    .unwrap();
    let before = snapshot(&f.0);
    let o = run();
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(snapshot(&f.0), before);
}
#[test]
fn inspection_refuses_uncheckpointed_wal_without_touching_it() {
    let f = Fixture::new();
    let db = f.db();
    let mut wal = db.as_os_str().to_owned();
    wal.push("-wal");
    fs::write(PathBuf::from(wal), "uncheckpointed").unwrap();
    let before = snapshot(&f.0);
    let o = f
        .command()
        .env("PRTS_DATA_DB", db)
        .args(["data", "verify", "-o", "json"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(snapshot(&f.0), before);
}

#[test]
fn artwork_hash_checks_are_explicit_and_leave_files_unchanged() {
    use sha2::Digest;
    let f = Fixture::new();
    let db = f.db();
    let images = f.0.join("images");
    let generation = images.join(".releases/fixture");
    fs::create_dir_all(&generation).unwrap();
    let png = b"\x89PNG\r\n\x1a\nfixture-image";
    fs::write(generation.join("image.png"), png).unwrap();
    fs::write(
        images.join(".images_meta.json"),
        r#"{"generation_root":".releases/fixture"}"#,
    )
    .unwrap();
    let index = serde_json::json!({"schemaVersion":"akdp-images/v1","baselineVersion":"fixture","currentVersion":"fixture","artworks":{"fixture":{"kind":"base","shard":"chararts","large":{"file":"image.png","w":1,"h":1,"bytes":png.len(),"sha256":format!("{:x}",sha2::Sha256::digest(png))}}}});
    fs::write(
        generation.join("index.json"),
        serde_json::to_vec(&index).unwrap(),
    )
    .unwrap();
    let run = || {
        f.command()
            .env("PRTS_DATA_DB", &db)
            .env("PRTS_IMAGE_DIR", &images)
            .env("LOCAL_IMAGE", "true")
            .args(["data", "verify", "-o", "json"])
            .output()
            .unwrap()
    };
    let before = snapshot(&f.0);
    let out = run();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(snapshot(&f.0), before);
    fs::write(
        generation.join("image.png"),
        b"\x89PNG\r\n\x1a\ndamaged-image",
    )
    .unwrap();
    let before = snapshot(&f.0);
    let out = run();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(snapshot(&f.0), before);
}

#[test]
fn artwork_verify_rejects_oversized_index_and_invalid_png_with_matching_digest() {
    use sha2::Digest;
    let f = Fixture::new();
    let db = f.db();
    let images = f.0.join("images");
    let generation = images.join("active");
    fs::create_dir_all(&generation).unwrap();
    fs::write(
        images.join(".images_meta.json"),
        r#"{"generation_root":"active"}"#,
    )
    .unwrap();
    for (png, oversized_index, problem) in [
        (
            b"\x89PNG\r\n\x1a\nvalid".to_vec(),
            true,
            "artwork index exceeds",
        ),
        (b"not a PNG".to_vec(), false, "invalid PNG signature"),
        (artwork::oversized_png(), false, "artwork PNG exceeds"),
    ] {
        fs::write(generation.join("image.png"), &png).unwrap();
        let index = serde_json::json!({
            "schemaVersion":"akdp-images/v1","baselineVersion":"a","currentVersion":"a",
            "artworks":{"fixture":{"large":{"file":"image.png","w":1,"h":1,"bytes":png.len(),
                "sha256":format!("{:x}",sha2::Sha256::digest(&png))}}}
        });
        let bytes = if oversized_index {
            artwork::oversized_index(&index)
        } else {
            serde_json::to_vec(&index).unwrap()
        };
        fs::write(generation.join("index.json"), bytes).unwrap();
        let out = f
            .command()
            .env("PRTS_DATA_DB", &db)
            .env("PRTS_IMAGE_DIR", &images)
            .env("LOCAL_IMAGE", "true")
            .args(["data", "verify", "-o", "json"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(
            json(&out)["checks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|check| {
                    check["name"] == "images"
                        && check["status"] == "error"
                        && check["message"]
                            .as_str()
                            .is_some_and(|s| s.contains(problem))
                }),
            "{out:?}"
        );
    }
}

#[test]
fn doctor_reports_disk_space_without_mutating_directories() {
    let f = Fixture::new();
    let before = snapshot(&f.0);
    let out = f.command().args(["doctor", "-o", "json"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let body = json(&out);
    let disk_space = body["disk_space"]
        .as_array()
        .expect("doctor JSON includes disk_space array");
    assert!(!disk_space.is_empty());
    assert!(disk_space.iter().all(|entry| {
        entry["recommended_bytes"].as_u64().is_some_and(|n| n > 0)
            && entry["available_bytes"].as_u64().is_some()
            && matches!(entry["status"].as_str(), Some("ok" | "warning"))
    }));
    let checks = body["checks"].as_array().unwrap();
    assert!(checks.iter().any(|c| c["name"] == "disk_space"));
    assert_eq!(snapshot(&f.0), before);
}

#[test]
fn bundled_zip_archives_pass_status_and_verify_and_detect_corrupt_entries() {
    let f = Fixture::new();
    let bundle = f.0.join("bundle");
    let declarations: serde_json::Value =
        serde_json::from_str(include_str!("../contracts/data-declarations.json")).unwrap();
    let datasets = declarations["datasets"].as_array().unwrap();
    let excel_files: Vec<String> = datasets[0]["requiredFiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    let levels_files: Vec<String> = datasets[1]["requiredFiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();

    let excel_zip = bundle.join("gamedata").join("zh_CN-excel.zip");
    let levels_zip = bundle.join("gamedata-levels").join("zh_CN-levels.zip");
    let story_zip = bundle.join("storyjson").join("zh_CN.zip");
    let excel_entries: Vec<(&str, &[u8])> = excel_files
        .iter()
        .map(|p| (p.as_str(), &b"{}"[..]))
        .collect();
    let levels_entries: Vec<(&str, &[u8])> = levels_files
        .iter()
        .map(|p| (p.as_str(), &b"{}"[..]))
        .collect();
    prts_mcp_rust::storage::write_zip_entries(&excel_zip, &excel_entries).unwrap();
    prts_mcp_rust::storage::write_zip_entries(&levels_zip, &levels_entries).unwrap();
    prts_mcp_rust::storage::write_zip_entries(
        &story_zip,
        &[
            ("zh_CN/gamedata/excel/story_review_table.json", b"{}"),
            ("zh_CN/storyinfo.json", b"{}"),
        ],
    )
    .unwrap();

    // Status reports json backend and points json_paths at the ZIP archives.
    let before = snapshot(&f.0);
    let status_out = f
        .command()
        .arg("--bundle-root")
        .arg(&bundle)
        .args(["data", "status", "-o", "json"])
        .output()
        .unwrap();
    assert!(status_out.status.success(), "{status_out:?}");
    let status = json(&status_out);
    assert_eq!(status["available_backend"], "json");
    assert_eq!(
        status["json_paths"]["excel"],
        excel_zip.to_string_lossy().as_ref()
    );
    assert_eq!(
        status["json_paths"]["levels"],
        levels_zip.to_string_lossy().as_ref()
    );
    assert_eq!(
        status["json_paths"]["story"],
        story_zip.to_string_lossy().as_ref()
    );
    assert_eq!(snapshot(&f.0), before);

    // Full verify validates all three ZIP archives without writing anything.
    let verify_out = f
        .command()
        .arg("--bundle-root")
        .arg(&bundle)
        .args(["data", "verify", "-o", "json"])
        .output()
        .unwrap();
    assert!(verify_out.status.success(), "{verify_out:?}");
    let verify = json(&verify_out);
    assert_eq!(verify["ok"], true);
    assert_eq!(verify["available_backend"], "json");
    let checks = verify["checks"].as_array().unwrap();
    for name in ["excel", "levels", "story"] {
        assert!(
            checks
                .iter()
                .any(|c| c["name"] == name && c["status"] == "ok"),
            "missing ok check for {name}: {checks:?}"
        );
    }
    assert_eq!(snapshot(&f.0), before);

    // Read-only bundle (0555 dirs / 0444 files on Unix) passes verify cleanly.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for file in [&excel_zip, &levels_zip, &story_zip] {
            fs::set_permissions(file, fs::Permissions::from_mode(0o444)).unwrap();
        }
        for dir in [
            bundle.join("gamedata"),
            bundle.join("gamedata-levels"),
            bundle.join("storyjson"),
            bundle.clone(),
        ] {
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
        }
        let ro_out = f
            .command()
            .arg("--bundle-root")
            .arg(&bundle)
            .args(["data", "verify", "-o", "json"])
            .output()
            .unwrap();
        // Restore write bits before assertions so Fixture::drop can clean up.
        for dir in [
            bundle.clone(),
            bundle.join("gamedata"),
            bundle.join("gamedata-levels"),
            bundle.join("storyjson"),
        ] {
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        }
        for file in [&excel_zip, &levels_zip, &story_zip] {
            fs::set_permissions(file, fs::Permissions::from_mode(0o644)).unwrap();
        }
        assert!(ro_out.status.success(), "{ro_out:?}");
        assert_eq!(json(&ro_out)["ok"], true);
    }

    // A corrupt JSON entry inside zh_CN-levels.zip is caught by `data verify`.
    let mut bad_levels = levels_entries;
    bad_levels.push(("zh_CN/gamedata/levels/bad_stage.json", b"{broken"));
    prts_mcp_rust::storage::write_zip_entries(&levels_zip, &bad_levels).unwrap();
    let bad_out = f
        .command()
        .arg("--bundle-root")
        .arg(&bundle)
        .args(["data", "verify", "-o", "json"])
        .output()
        .unwrap();
    assert_eq!(bad_out.status.code(), Some(1), "{bad_out:?}");
    let bad = json(&bad_out);
    assert_eq!(bad["ok"], false);
    assert!(bad["checks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["name"] == "levels" && c["status"] == "error"));
}

#[test]
fn doctor_reports_release_signature_status_across_source_modes() {
    use base64::Engine as _;
    use ring::signature::KeyPair as _;

    let rng = ring::rand::SystemRandom::new();
    let pkcs8 = ring::signature::Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    let keypair = ring::signature::Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
    let keynum = 0xCAFE_BABE_0000_0001u64.to_le_bytes();
    let mut pub_blob = Vec::with_capacity(42);
    pub_blob.extend_from_slice(b"Ed");
    pub_blob.extend_from_slice(&keynum);
    pub_blob.extend_from_slice(keypair.public_key().as_ref());
    let custom_pubkey = base64::engine::general_purpose::STANDARD.encode(&pub_blob);

    let f = Fixture::new();

    // 1. Default source: official_required.
    let out = f.command().args(["doctor", "-o", "json"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let body = json(&out);
    assert_eq!(body["release_signature"]["mode"], "official_required");
    assert_eq!(body["release_signature"]["enforced"], true);
    assert!(body["checks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["name"] == "release_signature" && c["status"] == "ok"));

    // 2. Custom source without pubkey: custom_disabled, ok status, neutral message.
    let out = f
        .command()
        .env("PRTS_DATA_SOURCE_REPO", "team/assets")
        .args(["doctor", "-o", "json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let body = json(&out);
    assert_eq!(body["release_signature"]["mode"], "custom_disabled");
    assert_eq!(body["release_signature"]["enforced"], false);
    assert!(body["checks"].as_array().unwrap().iter().any(|c| {
        c["name"] == "release_signature"
            && c["status"] == "ok"
            && c["message"].as_str().is_some_and(|m| m.contains("未启用"))
    }));

    // 3. Custom source WITH pubkey: custom_required with keyId.
    let out = f
        .command()
        .env("PRTS_DATA_SOURCE_REPO", "team/assets")
        .env("PRTS_DATA_SOURCE_PUBKEY", &custom_pubkey)
        .args(["doctor", "-o", "json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let body = json(&out);
    assert_eq!(body["release_signature"]["mode"], "custom_required");
    assert_eq!(body["release_signature"]["enforced"], true);
    assert_eq!(
        body["release_signature"]["key_ids"],
        serde_json::json!(["CAFEBABE00000001"])
    );
}
