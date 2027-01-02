#[path = "support/artwork.rs"]
mod artwork;

use async_trait::async_trait;
use prts_mcp_rust::config::DataSource;
use prts_mcp_rust::sync::{
    images_meta::{active_generation, load_meta},
    images_sync::{sync_images as production_sync_images, ImagesSyncOpts},
    images_v2_sync,
    transport::{DownloadStats, Transport, TransportError},
    types::{SyncResult, SyncStatus},
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// Direct helper invoking the dormant `images_v2_sync::run_selected` module
/// now that `images_sync::sync_images` no longer auto-probes `images2-*`
/// (ADR-0032).
async fn sync_images(root: &Path, transport: &dyn Transport, opts: ImagesSyncOpts) -> SyncResult {
    let offline = |error: &str| {
        if active_generation(root).is_some() {
            let ver = load_meta(root).and_then(|m| {
                m.get("currentVersion")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            });
            SyncResult::new(SyncStatus::OfflineFallback, ver, Some(error.to_string()))
        } else {
            SyncResult::new(SyncStatus::NoData, None, Some(error.to_string()))
        }
    };
    let source = DataSource::default();
    let Some(releases) =
        prts_mcp_rust::sync::discovery::list_releases(transport, &source, 10_000).await
    else {
        return offline("Network unavailable");
    };
    let v2 = releases
        .iter()
        .filter(|r| {
            r["tag_name"].as_str().is_some_and(|tag| {
                tag.starts_with("images2-") && !tag.starts_with("images2-baseline-")
            })
        })
        .max_by_key(|r| r["tag_name"].as_str().unwrap_or_default())
        .cloned();
    let Some(release) = v2 else {
        return offline("No v2 release available; keeping active v2 generation");
    };
    let tag = release["tag_name"].as_str().unwrap_or_default();
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(".images-writer.lock"))
        .unwrap();
    lock.lock().unwrap();
    let lease = Arc::new(lock);
    match images_v2_sync::run_selected(root, transport, &source, opts.include_original, tag, lease)
        .await
    {
        Ok(result) => result,
        Err(error) => offline(&error),
    }
}

#[tokio::test]
async fn production_sync_images_never_auto_probes_images2_releases_per_adr_0032() {
    let root = Temp::new();
    let mut world = World::new();
    world.add("26-01-01", None, b"first");
    // Only `images2-*` exists remotely -> production `sync_images` MUST NOT touch it.
    let result = production_sync_images(&root.0, &world, opts()).await;
    assert_eq!(result.status, SyncStatus::NoData);
    assert_eq!(
        result.error.as_deref(),
        Some("No images delta release found")
    );
    assert!(
        world.downloads.lock().unwrap().is_empty(),
        "production sync_images must not download any images2-* asset"
    );
    assert!(active_generation(&root.0).is_none());
}

#[tokio::test]
async fn on_disk_v2_generation_remains_readable_by_readonly_inspection() {
    let root = Temp::new();
    let mut world = World::new();
    world.add("26-01-01", None, b"readable-v2");
    assert_eq!(
        sync_images(&root.0, &world, opts()).await.status,
        SyncStatus::Updated
    );
    let gen = active_generation(&root.0).expect("v2 generation active");
    let index_bytes = std::fs::read(gen.join("index.json")).unwrap();
    let value: Value = serde_json::from_slice(&index_bytes).unwrap();
    let parsed = prts_mcp_rust::contracts::images::parse_index(&value).expect("v2 index readable");
    assert_eq!(parsed.current_version, "26-01-01");
    let variant = &parsed.artworks["a"].variants["large"];
    let disk_bytes = std::fs::read(gen.join(&variant.file)).unwrap();
    assert_eq!(disk_bytes, png(b"readable-v2"));
    assert_eq!(hash(&disk_bytes), variant.sha256);
}
fn png(payload: &[u8]) -> Vec<u8> {
    [b"\x89PNG\r\n\x1a\n".as_slice(), payload].concat()
}

fn hash(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}
fn zip(name: &str, data: &[u8]) -> Vec<u8> {
    let mut output = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    output
        .start_file(name, zip::write::SimpleFileOptions::default())
        .unwrap();
    output.write_all(data).unwrap();
    output.finish().unwrap().into_inner()
}
struct World {
    releases: Vec<Value>,
    files: HashMap<String, Vec<u8>>,
    downloads: Mutex<Vec<String>>,
    pause_index: Option<tokio::sync::Notify>,
}
impl World {
    fn new() -> Self {
        Self {
            releases: vec![],
            files: HashMap::new(),
            downloads: Mutex::new(vec![]),
            pause_index: None,
        }
    }
    fn add(&mut self, version: &str, previous: Option<&Value>, data: &[u8]) -> Value {
        self.add_raw(version, previous, &png(data))
    }

    fn add_raw(&mut self, version: &str, previous: Option<&Value>, data: &[u8]) -> Value {
        let archive = zip("a.png", data);
        let file = format!("{version}.zip");
        let part = json!({"file":file,"bytes":archive.len(),"sha256":hash(&archive),"group":"chararts-large","members":{"a.png":{"bytes":data.len(),"sha256":hash(data),"group":"chararts-large"}}});
        let index = json!({"schemaVersion":"akdp-images/v2", "currentVersion":version,
            "baselineVersion": previous.map(|p| p["baselineVersion"].clone()).unwrap_or(json!(version)),
            "previousVersion":previous.map(|p| p["currentVersion"].clone()),
            "baselineParts":previous.map(|p|p["baselineParts"].clone()).unwrap_or(json!([part.clone()])),
            "deltaParts":if previous.is_some() {json!([part])} else {json!([])},
            "artworks":{"a":{"kind":"base","shard":"chararts","large":{"file":"a.png","w":1,"h":1,"bytes":data.len(),"sha256":hash(data)}}}});
        let tag = format!("images2-{version}");
        self.releases
            .push(json!({"tag_name":tag,"assets":[{"name":"index.json"}]}));
        self.files.insert(
            format!("{tag}/index.json"),
            serde_json::to_vec(&index).unwrap(),
        );
        let archive_tag = if previous.is_some() {
            tag
        } else {
            format!("images2-baseline-{version}")
        };
        self.files.insert(format!("{archive_tag}/{file}"), archive);
        index
    }
}
#[async_trait]
impl Transport for World {
    async fn download_file_limited(
        &self,
        url: &str,
        dest: &Path,
        timeout_ms: u64,
        limit: u64,
    ) -> Result<u64, TransportError> {
        let key = url.split("/download/").nth(1).unwrap();
        if self.files.get(key).is_some_and(|b| b.len() as u64 > limit) {
            return Err(TransportError::Network(
                "download exceeds declared length".into(),
            ));
        }
        self.download(url, dest, timeout_ms).await.map(|s| s.bytes)
    }

    async fn fetch_json(&self, _: &str, _: u64) -> Result<Value, TransportError> {
        Ok(json!(self.releases))
    }
    async fn download(
        &self,
        url: &str,
        dest: &Path,
        _: u64,
    ) -> Result<DownloadStats, TransportError> {
        let key = url.split("/download/").nth(1).unwrap();
        self.downloads.lock().unwrap().push(key.into());
        let bytes = self
            .files
            .get(key)
            .ok_or_else(|| TransportError::Network("missing fixture".into()))?;
        if key.ends_with("/index.json") {
            if let Some(ready) = &self.pause_index {
                std::fs::write(dest, b"{").unwrap();
                ready.notify_one();
                std::future::pending::<()>().await;
            }
        }
        std::fs::write(dest, bytes).unwrap();
        Ok(DownloadStats {
            bytes: bytes.len() as u64,
            sha256: hash(bytes),
        })
    }
    fn mirrors(&self) -> Vec<String> {
        vec![]
    }
}
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("images-v2-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn opts() -> ImagesSyncOpts {
    ImagesSyncOpts {
        include_original: false,
        force_check: true,
    }
}

#[tokio::test]
async fn changed_existing_image_uses_only_new_delta() {
    let root = Temp::new();
    let mut w = World::new();
    let p = w.add("26-01-01", None, b"first");
    assert_eq!(
        sync_images(&root.0, &w, opts()).await.status,
        SyncStatus::Updated
    );
    w.downloads.lock().unwrap().clear();
    w.add("26-01-02", Some(&p), b"changed");
    let result = sync_images(&root.0, &w, opts()).await;
    assert_eq!(result.status, SyncStatus::Updated, "{:?}", result.error);
    let got = w.downloads.lock().unwrap().clone();
    assert_eq!(
        got,
        vec![
            "images2-26-01-02/index.json",
            "images2-26-01-02/26-01-02.zip"
        ]
    );
    assert_eq!(
        std::fs::read(active_generation(&root.0).unwrap().join("a.png")).unwrap(),
        png(b"changed")
    );
    assert_eq!(
        sync_images(&root.0, &w, opts()).await.status,
        SyncStatus::UpToDate
    );
}

#[tokio::test]
async fn new_baseline_reuses_matching_file_without_fetching_part() {
    let root = Temp::new();
    let mut w = World::new();
    w.add("26-01-01", None, b"same");
    sync_images(&root.0, &w, opts()).await;
    w.downloads.lock().unwrap().clear();
    w.add("26-04-01", None, b"same");
    assert_eq!(
        sync_images(&root.0, &w, opts()).await.status,
        SyncStatus::Updated
    );
    assert_eq!(
        *w.downloads.lock().unwrap(),
        vec!["images2-26-04-01/index.json"]
    );
}

#[tokio::test]
async fn corrupt_part_preserves_previous_generation_and_v2_never_downgrades_to_v1() {
    let root = Temp::new();
    let mut w = World::new();
    let p = w.add("26-01-01", None, b"old");
    sync_images(&root.0, &w, opts()).await;
    let before = active_generation(&root.0).unwrap();
    w.add("26-01-02", Some(&p), b"new");
    w.files
        .insert("images2-26-01-02/26-01-02.zip".into(), b"bad".to_vec());
    assert_eq!(
        sync_images(&root.0, &w, opts()).await.status,
        SyncStatus::OfflineFallback
    );
    assert_eq!(active_generation(&root.0).unwrap(), before);
    w.releases = vec![json!({"tag_name":"images-26-07-01","assets":[]})];
    assert_eq!(
        sync_images(&root.0, &w, opts()).await.status,
        SyncStatus::OfflineFallback
    );
    assert_eq!(active_generation(&root.0).unwrap(), before);
}

#[tokio::test]
async fn deletion_and_empty_delta_are_consistent() {
    let root = Temp::new();
    let mut world = World::new();
    let baseline = world.add("26-01-01", None, b"keep");
    sync_images(&root.0, &world, opts()).await;
    let mut empty = world.add("26-01-02", Some(&baseline), b"unused");
    empty["artworks"] = json!({});
    empty["deltaParts"] = json!([]);
    world.files.insert(
        "images2-26-01-02/index.json".into(),
        serde_json::to_vec(&empty).unwrap(),
    );
    world.downloads.lock().unwrap().clear();
    assert_eq!(
        sync_images(&root.0, &world, opts()).await.status,
        SyncStatus::Updated
    );
    assert!(!active_generation(&root.0).unwrap().join("a.png").exists());
    assert_eq!(
        *world.downloads.lock().unwrap(),
        vec!["images2-26-01-02/index.json"]
    );
}

#[test]
fn typed_parser_rejects_bad_parts_paths_and_variants() {
    let mut world = World::new();
    let valid = world.add("26-01-01", None, b"png");
    assert!(prts_mcp_rust::sync::images_v2::parse(&valid).is_ok());
    for (pointer, bad) in [
        ("/baselineParts/0/file", json!("../escape.zip")),
        ("/baselineParts/0/bytes", json!(2147483648u64)),
        ("/baselineParts/0/sha256", json!("bad")),
        ("/baselineParts/0/members/a.png/group", json!("wrong")),
        ("/artworks/a/large/bytes", json!(-1)),
        ("/artworks/a/large/w", json!(0)),
        ("/previousVersion", json!("26-01-01")),
    ] {
        let mut invalid = valid.clone();
        *invalid.pointer_mut(pointer).unwrap() = bad;
        assert!(
            prts_mcp_rust::sync::images_v2::parse(&invalid).is_err(),
            "{pointer}"
        );
    }
    let mut invalid = valid.clone();
    invalid["artworks"]["a"]["original"] = json!({"file": "bad"});
    assert!(prts_mcp_rust::sync::images_v2::parse(&invalid).is_err());
}

#[tokio::test]
async fn original_toggle_fetches_only_missing_group_and_removes_disabled_files() {
    let root = Temp::new();
    let mut world = World::new();
    let mut index = world.add("26-01-01", None, b"large");
    let bytes = png(b"original");
    let bytes = bytes.as_slice();
    let archive = zip("o.png", bytes);
    index["artworks"]["a"]["original"] =
        json!({"file":"o.png","w":2,"h":2,"bytes":bytes.len(),"sha256":hash(bytes)});
    index["baselineParts"].as_array_mut().unwrap().push(json!({"file":"original.zip","bytes":archive.len(),"sha256":hash(&archive),"group":"chararts-original","members":{"o.png":{"bytes":bytes.len(),"sha256":hash(bytes),"group":"chararts-original"}}}));
    world.files.insert(
        "images2-26-01-01/index.json".into(),
        serde_json::to_vec(&index).unwrap(),
    );
    world
        .files
        .insert("images2-baseline-26-01-01/original.zip".into(), archive);
    sync_images(&root.0, &world, opts()).await;
    assert!(!active_generation(&root.0).unwrap().join("o.png").exists());
    assert!(!world
        .downloads
        .lock()
        .unwrap()
        .iter()
        .any(|name| name.ends_with("original.zip")));
    world.downloads.lock().unwrap().clear();
    let result = sync_images(
        &root.0,
        &world,
        ImagesSyncOpts {
            include_original: true,
            force_check: true,
        },
    )
    .await;
    assert_eq!(result.status, SyncStatus::Updated, "{:?}", result.error);
    assert_eq!(
        *world.downloads.lock().unwrap(),
        vec![
            "images2-26-01-01/index.json",
            "images2-baseline-26-01-01/original.zip"
        ]
    );
    assert!(active_generation(&root.0).unwrap().join("o.png").is_file());
    world.downloads.lock().unwrap().clear();
    assert_eq!(
        sync_images(&root.0, &world, opts()).await.status,
        SyncStatus::Updated
    );
    assert!(!active_generation(&root.0).unwrap().join("o.png").exists());
    assert_eq!(
        *world.downloads.lock().unwrap(),
        vec!["images2-26-01-01/index.json"]
    );
}

#[tokio::test]
async fn verified_part_cache_is_reused_after_failed_activation() {
    let root = Temp::new();
    std::fs::create_dir(root.0.join(".v2-cache")).unwrap();
    std::fs::write(
        root.0.join(".v2-cache/obsolete.tmp"),
        b"old interrupted version",
    )
    .unwrap();
    let mut world = World::new();
    let mut index = world.add("26-01-01", None, b"first");
    let data = png(b"second");
    let data = data.as_slice();
    let archive = zip("b.png", data);
    index["artworks"]["b"] = json!({"shard":"chararts","large":{"file":"b.png","w":1,"h":1,"bytes":data.len(),"sha256":hash(data)}});
    index["baselineParts"].as_array_mut().unwrap().push(json!({"file":"second.zip","bytes":archive.len(),"sha256":hash(&archive),"group":"chararts-large","members":{"b.png":{"bytes":data.len(),"sha256":hash(data),"group":"chararts-large"}}}));
    world.files.insert(
        "images2-26-01-01/index.json".into(),
        serde_json::to_vec(&index).unwrap(),
    );
    world.files.insert(
        "images2-baseline-26-01-01/second.zip".into(),
        b"bad".to_vec(),
    );
    assert_eq!(
        sync_images(&root.0, &world, opts()).await.status,
        SyncStatus::NoData
    );
    assert!(active_generation(&root.0).is_none());
    assert!(!root.0.join(".v2-cache/obsolete.tmp").exists());
    world
        .files
        .insert("images2-baseline-26-01-01/second.zip".into(), archive);
    world.downloads.lock().unwrap().clear();
    assert_eq!(
        sync_images(&root.0, &world, opts()).await.status,
        SyncStatus::Updated
    );
    assert_eq!(
        *world.downloads.lock().unwrap(),
        vec![
            "images2-26-01-01/index.json",
            "images2-baseline-26-01-01/second.zip"
        ]
    );
    assert!(!root.0.join(".v2-cache").exists());
}

#[tokio::test]
async fn old_v1_generations_migrate_by_verified_bytes_without_mutating_old_files() {
    for (version, old_bytes, expect_part) in [
        ("25-10-01", png(b"current"), false),
        ("26-01-01", png(b"stale"), true),
    ] {
        let root = Temp::new();
        let mut world = World::new();
        world.add("26-04-01", None, b"current");
        let old = root.0.join(".releases/legacy");
        std::fs::create_dir_all(&old).unwrap();
        let old_bytes = old_bytes.as_slice();
        std::fs::write(old.join("a.png"), old_bytes).unwrap();
        std::fs::write(old.join("index.json"), serde_json::to_vec(&json!({"schemaVersion":"akdp-images/v1","baselineVersion":version,"currentVersion":version,"shards":{},"artworks":{"a":{"shard":"chararts","large":{"file":"a.png","w":1,"h":1,"bytes":old_bytes.len(),"sha256":hash(old_bytes)}}}})).unwrap()).unwrap();
        std::fs::write(root.0.join(".images_meta.json"), serde_json::to_vec(&json!({"schemaVersion":"akdp-images/v1","baselineVersion":version,"currentVersion":version,"generation_root":".releases/legacy","shardsSynced":[]})).unwrap()).unwrap();
        let result = sync_images(&root.0, &world, opts()).await;
        assert_eq!(result.status, SyncStatus::Updated, "{:?}", result.error);
        let requests = world.downloads.lock().unwrap();
        assert_eq!(
            requests.iter().any(|url| url.ends_with(".zip")),
            expect_part
        );
        assert_eq!(
            std::fs::read(active_generation(&root.0).unwrap().join("a.png")).unwrap(),
            png(b"current")
        );
        assert_eq!(std::fs::read(old.join("a.png")).unwrap(), old_bytes);
    }
}

#[tokio::test]
async fn unchanged_tag_skips_index_and_generation_reads() {
    let root = Temp::new();
    let mut world = World::new();
    world.add("26-01-01", None, b"first");
    sync_images(&root.0, &world, opts()).await;
    // A missing file proves the idle check reads neither the index nor the generation.
    std::fs::remove_file(active_generation(&root.0).unwrap().join("a.png")).unwrap();
    world.downloads.lock().unwrap().clear();
    assert_eq!(
        sync_images(&root.0, &world, opts()).await.status,
        SyncStatus::UpToDate
    );
    assert!(world.downloads.lock().unwrap().is_empty());
}

#[tokio::test]
async fn unrecoverable_reused_file_falls_back_to_baseline_parts() {
    let root = Temp::new();
    let mut world = World::new();
    let mut base = world.add("26-01-01", None, b"first");
    let data = png(b"second");
    let data = data.as_slice();
    let archive = zip("b.png", data);
    let artwork = json!({"shard":"chararts","large":{"file":"b.png","w":1,"h":1,"bytes":data.len(),"sha256":hash(data)}});
    base["artworks"]["b"] = artwork.clone();
    base["baselineParts"].as_array_mut().unwrap().push(json!({"file":"second.zip","bytes":archive.len(),"sha256":hash(&archive),"group":"chararts-large","members":{"b.png":{"bytes":data.len(),"sha256":hash(data),"group":"chararts-large"}}}));
    world.files.insert(
        "images2-26-01-01/index.json".into(),
        serde_json::to_vec(&base).unwrap(),
    );
    world
        .files
        .insert("images2-baseline-26-01-01/second.zip".into(), archive);
    assert_eq!(
        sync_images(&root.0, &world, opts()).await.status,
        SyncStatus::Updated
    );
    std::fs::write(
        active_generation(&root.0).unwrap().join("b.png"),
        b"corrupt",
    )
    .unwrap();
    let mut next = world.add("26-01-02", Some(&base), b"changed");
    next["artworks"]["b"] = artwork;
    world.files.insert(
        "images2-26-01-02/index.json".into(),
        serde_json::to_vec(&next).unwrap(),
    );
    world.downloads.lock().unwrap().clear();
    let result = sync_images(&root.0, &world, opts()).await;
    assert_eq!(result.status, SyncStatus::Updated, "{:?}", result.error);
    assert_eq!(
        *world.downloads.lock().unwrap(),
        vec![
            "images2-26-01-02/index.json",
            "images2-26-01-01/index.json",
            "images2-baseline-26-01-01/26-01-01.zip",
            "images2-baseline-26-01-01/second.zip",
            "images2-26-01-02/26-01-02.zip"
        ]
    );
    let generation = active_generation(&root.0).unwrap();
    assert_eq!(
        std::fs::read(generation.join("a.png")).unwrap(),
        png(b"changed")
    );
    assert_eq!(std::fs::read(generation.join("b.png")).unwrap(), data);
}

#[tokio::test]
async fn delta_member_that_misses_the_target_digest_keeps_previous_generation() {
    let root = Temp::new();
    let mut world = World::new();
    let base = world.add("26-01-01", None, b"first");
    sync_images(&root.0, &world, opts()).await;
    let before = active_generation(&root.0).unwrap();
    let mut next = world.add("26-01-02", Some(&base), b"second");
    next["artworks"]["a"]["large"]["sha256"] = json!(hash(b"other"));
    world.files.insert(
        "images2-26-01-02/index.json".into(),
        serde_json::to_vec(&next).unwrap(),
    );
    let result = sync_images(&root.0, &world, opts()).await;
    assert_eq!(result.status, SyncStatus::OfflineFallback);
    assert!(result
        .error
        .as_deref()
        .is_some_and(|error| error.contains("target mismatch: a.png")));
    assert_eq!(active_generation(&root.0).unwrap(), before);
    assert_eq!(std::fs::read(before.join("a.png")).unwrap(), png(b"first"));
}

#[tokio::test]
async fn mid_chain_fallback_resumes_walk_without_refetching() {
    let root = Temp::new();
    let mut world = World::new();
    let mut base = world.add("26-01-01", None, b"first");
    let data = png(b"stable");
    let data = data.as_slice();
    let archive = zip("b.png", data);
    let artwork = json!({"shard":"chararts","large":{"file":"b.png","w":1,"h":1,"bytes":data.len(),"sha256":hash(data)}});
    base["artworks"]["b"] = artwork.clone();
    base["baselineParts"].as_array_mut().unwrap().push(json!({"file":"b.zip","bytes":archive.len(),"sha256":hash(&archive),"group":"chararts-large","members":{"b.png":{"bytes":data.len(),"sha256":hash(data),"group":"chararts-large"}}}));
    world.files.insert(
        "images2-26-01-01/index.json".into(),
        serde_json::to_vec(&base).unwrap(),
    );
    world
        .files
        .insert("images2-baseline-26-01-01/b.zip".into(), archive);
    let mut middle = world.add("26-01-02", Some(&base), b"second");
    middle["artworks"]["b"] = artwork.clone();
    world.files.insert(
        "images2-26-01-02/index.json".into(),
        serde_json::to_vec(&middle).unwrap(),
    );
    let result = sync_images(&root.0, &world, opts()).await;
    assert_eq!(result.status, SyncStatus::Updated, "{:?}", result.error);
    std::fs::write(
        active_generation(&root.0).unwrap().join("b.png"),
        b"corrupt",
    )
    .unwrap();
    let mut latest = world.add("26-01-03", Some(&middle), b"third");
    latest["artworks"]["b"] = artwork;
    world.files.insert(
        "images2-26-01-03/index.json".into(),
        serde_json::to_vec(&latest).unwrap(),
    );
    world.downloads.lock().unwrap().clear();
    let result = sync_images(&root.0, &world, opts()).await;
    assert_eq!(result.status, SyncStatus::Updated, "{:?}", result.error);
    assert_eq!(
        *world.downloads.lock().unwrap(),
        vec![
            "images2-26-01-03/index.json",
            "images2-26-01-02/index.json",
            "images2-26-01-01/index.json",
            "images2-baseline-26-01-01/26-01-01.zip",
            "images2-baseline-26-01-01/b.zip",
            "images2-26-01-02/26-01-02.zip",
            "images2-26-01-03/26-01-03.zip"
        ]
    );
    let generation = active_generation(&root.0).unwrap();
    assert_eq!(
        std::fs::read(generation.join("a.png")).unwrap(),
        png(b"third")
    );
    assert_eq!(std::fs::read(generation.join("b.png")).unwrap(), data);
}

#[tokio::test]
async fn uppercase_digests_sync_and_reuse_across_baselines() {
    let root = Temp::new();
    let mut world = World::new();
    for version in ["26-01-01", "26-02-01"] {
        let mut index = world.add(version, None, b"same");
        for pointer in [
            "/baselineParts/0/sha256",
            "/baselineParts/0/members/a.png/sha256",
            "/artworks/a/large/sha256",
        ] {
            let v = index.pointer_mut(pointer).unwrap();
            *v = json!(v.as_str().unwrap().to_ascii_uppercase());
        }
        world.files.insert(
            format!("images2-{version}/index.json"),
            serde_json::to_vec(&index).unwrap(),
        );
        world.downloads.lock().unwrap().clear();
        let result = sync_images(&root.0, &world, opts()).await;
        assert_eq!(result.status, SyncStatus::Updated, "{:?}", result.error);
        if version == "26-02-01" {
            assert_eq!(world.downloads.lock().unwrap().len(), 1);
        }
    }
}

#[tokio::test]
async fn oversized_member_is_rejected_before_digest_comparison() {
    let root = Temp::new();
    let mut world = World::new();
    let previous = world.add("26-01-01", None, b"old");
    sync_images(&root.0, &world, opts()).await;
    let active = active_generation(&root.0).unwrap();
    let mut index = world.add("26-01-02", Some(&previous), &vec![0; 200_000]);
    index["deltaParts"][0]["members"]["a.png"]["bytes"] = json!(1);
    world.files.insert(
        "images2-26-01-02/index.json".into(),
        serde_json::to_vec(&index).unwrap(),
    );
    let result = sync_images(&root.0, &world, opts()).await;
    assert!(result
        .error
        .unwrap()
        .contains("member exceeds declared length"));
    assert_eq!(active_generation(&root.0).unwrap(), active);
    assert_eq!(
        std::fs::read_dir(root.0.join(".releases")).unwrap().count(),
        1
    );
}

#[tokio::test]
async fn publication_failure_does_not_accumulate_candidates() {
    let root = Temp::new();
    let mut world = World::new();
    world.add("26-01-01", None, b"image");
    // A directory at the metadata destination makes atomic replacement fail on every platform.
    std::fs::create_dir(root.0.join(".images_meta.json")).unwrap();
    for _ in 0..3 {
        assert_eq!(
            sync_images(&root.0, &world, opts()).await.status,
            SyncStatus::NoData
        );
        assert_eq!(
            std::fs::read_dir(root.0.join(".releases")).unwrap().count(),
            0
        );
    }
    assert_eq!(
        world
            .downloads
            .lock()
            .unwrap()
            .iter()
            .filter(|p| p.ends_with(".zip"))
            .count(),
        1
    );
}

#[tokio::test]
async fn unchanged_generation_recovers_expired_orphans_only() {
    let root = Temp::new();
    let mut world = World::new();
    world.add("26-01-01", None, b"image");
    sync_images(&root.0, &world, opts()).await;
    let active = active_generation(&root.0).unwrap();
    assert!(!root.0.join(".index.tmp").exists());
    std::fs::write(root.0.join(".index.tmp"), b"abandoned").unwrap();
    let rel = root.0.join(".releases");
    for name in ["v2-orphan", "v2-recent", ".v2-abandoned.tmp", "unrelated"] {
        std::fs::create_dir(rel.join(name)).unwrap();
    }
    for path in [active.clone(), rel.join("v2-orphan"), rel.join("unrelated")] {
        filetime::set_file_mtime(path, filetime::FileTime::from_unix_time(0, 0)).unwrap();
    }
    assert_eq!(
        sync_images(&root.0, &world, opts()).await.status,
        SyncStatus::UpToDate
    );
    assert!(active.exists());
    assert!(!root.0.join(".index.tmp").exists());
    assert!(rel.join("v2-recent").exists());
    assert!(rel.join("unrelated").exists());
    assert!(!rel.join("v2-orphan").exists());
    assert!(!rel.join(".v2-abandoned.tmp").exists());
}

#[tokio::test]
async fn cancelled_index_download_removes_partial_file() {
    let root = Temp::new();
    let mut world = World::new();
    world.add("001", None, b"image");
    world.pause_index = Some(tokio::sync::Notify::new());
    let ready = world.pause_index.as_ref().unwrap().notified();
    let mut sync = Box::pin(sync_images(&root.0, &world, opts()));
    tokio::select! {
        _ = ready => (),
        result = &mut sync => panic!("unexpected sync completion: {result:?}"),
        _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => panic!("index download did not start"),
    }
    let tmp = root.0.join(".index.tmp");
    assert!(tmp.is_file());
    drop(sync);
    assert!(!tmp.exists());
}

#[tokio::test]
async fn predecessor_limit_and_invalid_indexes_leave_no_temporary_file() {
    let root = Temp::new();
    let mut w = World::new();
    let mut prior = w.add("000", None, b"first");
    for i in 1..=129 {
        prior = w.add(&format!("{i:03}"), Some(&prior), b"changed");
    }
    let result = sync_images(&root.0, &w, opts()).await;
    assert!(result.error.unwrap().contains("hop limit"));
    assert_eq!(w.downloads.lock().unwrap().len(), 129);
    assert!(!root.0.join(".index.tmp").exists());
    assert!(active_generation(&root.0).is_none());

    w.files
        .insert("images2-129/index.json".into(), b"{".to_vec());
    let result = sync_images(&root.0, &w, opts()).await;
    assert_eq!(result.status, SyncStatus::NoData);
    assert!(!root.0.join(".index.tmp").exists());
}

#[tokio::test]
async fn invalid_artwork_cannot_replace_v2_generation() {
    let root = Temp::new();
    let mut world = World::new();
    let base = world.add("001", None, b"old");
    assert_eq!(
        sync_images(&root.0, &world, opts()).await.status,
        SyncStatus::Updated
    );
    let active = active_generation(&root.0).unwrap();
    let index = world.add("002", Some(&base), b"candidate");
    world.files.insert(
        "images2-002/index.json".into(),
        artwork::oversized_index(&index),
    );
    for (version, problem) in [
        ("002", "download exceeds"),
        ("003", "invalid PNG signature"),
        ("004", "exceeds 32 MiB"),
    ] {
        if version == "003" {
            world.add_raw(version, Some(&base), b"not a PNG");
        } else if version == "004" {
            world.add_raw(version, Some(&base), &artwork::oversized_png());
        }
        let result = sync_images(&root.0, &world, opts()).await;
        assert_eq!(result.status, SyncStatus::OfflineFallback, "{result:?}");
        assert!(
            result.error.as_deref().is_some_and(|e| e.contains(problem)),
            "{result:?}"
        );
        assert_eq!(active_generation(&root.0).unwrap(), active);
        assert_eq!(std::fs::read(active.join("a.png")).unwrap(), png(b"old"));
        assert!(!root.0.join(".index.tmp").exists());
    }
}

#[tokio::test]
async fn matching_digest_cannot_reuse_non_png_from_old_generation() {
    let root = Temp::new();
    let mut world = World::new();
    world.add("001", None, b"old");
    sync_images(&root.0, &world, opts()).await;
    let active = active_generation(&root.0).unwrap();
    let invalid = b"not a PNG";
    std::fs::write(active.join("a.png"), invalid).unwrap();
    world.add_raw("002", None, invalid);
    world.downloads.lock().unwrap().clear();
    let result = sync_images(&root.0, &world, opts()).await;
    assert_eq!(result.status, SyncStatus::OfflineFallback);
    assert!(world
        .downloads
        .lock()
        .unwrap()
        .iter()
        .any(|url| url.ends_with("002.zip")));
    assert_eq!(active_generation(&root.0).unwrap(), active);
}

#[tokio::test]
async fn superseded_non_png_is_verified_but_only_final_delta_is_materialized() {
    let root = Temp::new();
    let mut world = World::new();
    let base = world.add_raw("001", None, b"not a PNG");
    world.add("002", Some(&base), b"replacement");
    let result = sync_images(&root.0, &world, opts()).await;
    assert_eq!(result.status, SyncStatus::Updated, "{result:?}");
    let active = active_generation(&root.0).unwrap();
    assert_eq!(
        std::fs::read(active.join("a.png")).unwrap(),
        png(b"replacement")
    );
    assert!(world
        .downloads
        .lock()
        .unwrap()
        .iter()
        .any(|key| key == "images2-baseline-001/001.zip"));
}

#[tokio::test]
async fn wrong_digest_in_superseded_member_still_blocks_activation() {
    let root = Temp::new();
    let mut world = World::new();
    let mut base = world.add_raw("001", None, b"not a PNG");
    base["baselineParts"][0]["members"]["a.png"]["sha256"] = json!(hash(b"different"));
    world.files.insert(
        "images2-001/index.json".into(),
        serde_json::to_vec(&base).unwrap(),
    );
    world.add("002", Some(&base), b"replacement");
    let result = sync_images(&root.0, &world, opts()).await;
    assert_eq!(result.status, SyncStatus::NoData);
    assert_eq!(result.error.as_deref(), Some("member digest mismatch"));
    assert!(active_generation(&root.0).is_none());
}

#[tokio::test]
async fn oversized_active_v2_index_forces_rebuild_without_reuse() {
    let root = Temp::new();
    let mut world = World::new();
    let index = world.add("002", None, b"image");
    sync_images(&root.0, &world, opts()).await;
    let before = active_generation(&root.0).unwrap();
    std::fs::write(before.join("index.json"), artwork::oversized_index(&index)).unwrap();
    world.downloads.lock().unwrap().clear();

    let result = sync_images(&root.0, &world, opts()).await;
    assert_eq!(result.status, SyncStatus::Updated, "{result:?}");
    let repaired = active_generation(&root.0).unwrap();
    assert_ne!(repaired, before);
    assert_eq!(
        std::fs::read(repaired.join("index.json")).unwrap(),
        serde_json::to_vec(&index).unwrap()
    );
    assert!(world
        .downloads
        .lock()
        .unwrap()
        .iter()
        .any(|key| key.ends_with(".zip")));
}

#[tokio::test]
async fn oversized_active_v2_index_cannot_lower_same_source_version_floor() {
    let root = Temp::new();
    let mut current = World::new();
    let index = current.add("002", None, b"new");
    sync_images(&root.0, &current, opts()).await;
    let before = active_generation(&root.0).unwrap();
    let pointer = root.0.join(".images_meta.json");
    let meta = std::fs::read(&pointer).unwrap();
    std::fs::write(before.join("index.json"), artwork::oversized_index(&index)).unwrap();

    let mut stale = World::new();
    stale.add("001", None, b"old");
    let result = sync_images(&root.0, &stale, opts()).await;
    assert_eq!(
        result.error.as_deref(),
        Some("refusing image version downgrade")
    );
    assert_eq!(std::fs::read(pointer).unwrap(), meta);
    assert_eq!(std::fs::read(before.join("a.png")).unwrap(), png(b"new"));
}

#[tokio::test]
async fn unreadable_prior_index_prevents_reuse_of_matching_png() {
    let root = Temp::new();
    let mut world = World::new();
    world.add("001", None, b"same");
    sync_images(&root.0, &world, opts()).await;
    let before = active_generation(&root.0).unwrap();
    std::fs::write(before.join("index.json"), b"{").unwrap();
    world.downloads.lock().unwrap().clear();

    world.add("002", None, b"same");
    let result = sync_images(&root.0, &world, opts()).await;
    assert_eq!(result.status, SyncStatus::Updated, "{result:?}");
    assert_eq!(
        *world.downloads.lock().unwrap(),
        ["images2-002/index.json", "images2-baseline-002/002.zip"]
    );
}
