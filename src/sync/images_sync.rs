//! AKDP image asset sync — port of TS `sync/imagesSync.ts`.
//!
//! Discovers `images-*` Releases, rebuilds a generation from baseline shard
//! zips (or the fast path: prior generation + newer deltas only), verifies
//! every synced variant's sha256 against the index, and atomically activates
//! `.releases/<generation>/` with the images meta pointer. Tag-isolated
//! discovery: images releases cannot use `/releases/latest`; version strings
//! are fixed-width so lexicographic order is chronological (created_at is
//! never trusted for chain order).

use crate::contracts::images::INDEX_FILE;
use crate::storage::generation::RELEASES_DIR;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::activation::safe_extract_zip;
use super::discovery::{asset_url_with_mirrors, list_releases, list_releases_paginated, published};
use super::images_meta::{
    active_generation, generation_meta, load_meta, parse_index, save_meta, version_hash,
    ImagesIndex, IMAGES_META,
};
use super::primitives::{prune_old_trees, random_suffix, TempFileGuard};
use super::transport::Transport;
use super::types::SyncError;
use super::types::{SyncResult, SyncStatus};

pub use crate::config::data_source::{
    DEFAULT_OWNER as IMAGES_REPO_OWNER, DEFAULT_REPO as IMAGES_REPO,
};
use crate::config::DataSource;

const DELTA_PREFIX: &str = "images-";
const BASELINE_PREFIX: &str = "images-baseline-";
const DELTA_ASSET_PREFIX: &str = "images-delta-";

pub use crate::contracts::images::{needed_shard_keys, DEFAULT_SHARD_KEYS, ORIGINAL_SHARD_KEYS};

fn images_tag_version(tag: &str) -> Option<String> {
    if let Some(rest) = tag.strip_prefix(BASELINE_PREFIX) {
        return Some(rest.to_string());
    }
    tag.strip_prefix(DELTA_PREFIX).map(str::to_string)
}

/// `enumerateDeltaChain`: deltas with baseline < v <= current; duplicates
/// fail closed (None). Fixed-width versions make lexicographic comparison
/// chronological.
pub fn enumerate_delta_chain(
    releases: &[Value],
    baseline_version: &str,
    current_version: &str,
) -> Option<Vec<(String, Value)>> {
    let mut chain: Vec<(String, Value)> = Vec::new();
    for release in releases.iter().filter(|r| published(r)) {
        let Some(tag) = release.get("tag_name").and_then(|t| t.as_str()) else {
            continue;
        };
        if tag.starts_with(BASELINE_PREFIX) {
            continue;
        }
        let Some(version) = images_tag_version(tag) else {
            continue;
        };
        if baseline_version < version.as_str() && version.as_str() <= current_version {
            chain.push((version, release.clone()));
        }
    }
    let unique: BTreeSet<&String> = chain.iter().map(|(v, _)| v).collect();
    if unique.len() != chain.len() {
        return None;
    }
    chain.sort_by(|a, b| a.0.cmp(&b.0));
    Some(chain)
}

fn shard_variant_names(shard_keys: &[String]) -> BTreeSet<String> {
    shard_keys
        .iter()
        .map(|k| k.rsplit('-').next().unwrap_or("").to_string())
        .collect()
}

/// Verify each synced variant PNG matches its index sha256 (#100); a wanted
/// variant file that is absent counts as a mismatch (incomplete shard).
/// Runs off the async worker pool using the bounded streaming `ring` hasher.
async fn verify_variant_hashes(
    staging: &Path,
    index: &ImagesIndex,
    shard_keys: &[String],
) -> Result<(), String> {
    let store = crate::storage::DirectoryStore::new(staging);
    let wanted = shard_variant_names(shard_keys);
    let mut targets: Vec<(PathBuf, String)> = Vec::new();
    for entry in index.artworks.values() {
        for (vname, variant) in &entry.variants {
            if wanted.contains(vname) {
                let path = store
                    .resolve(&variant.file)
                    .map_err(|_| "unsafe image variant path")?;
                targets.push((path, variant.sha256.clone()));
            }
        }
    }
    tokio::task::spawn_blocking(move || {
        let mut checked = 0usize;
        let mut mismatches = 0usize;
        for (png_path, expected) in targets {
            checked += 1;
            match crate::storage::digest::hash_file(&png_path) {
                Ok(actual) if actual == expected => {}
                _ => mismatches += 1,
            }
        }
        if mismatches > 0 {
            return Err(format!(
                "images sha256 verification failed: {mismatches} of {checked} variants mismatch"
            ));
        }
        Ok(())
    })
    .await
    .map_err(|e| format!("images sha256 verification task failed: {e}"))?
}

fn offline_or_no_data(image_dir: &Path, error: &str) -> SyncResult {
    if active_generation(image_dir).is_some() {
        let ver = load_meta(image_dir).and_then(|m| {
            m.get("currentVersion")
                .and_then(|v| v.as_str())
                .map(str::to_string)
        });
        SyncResult::new(SyncStatus::OfflineFallback, ver, Some(error.to_string()))
    } else {
        SyncResult::new(SyncStatus::NoData, None, Some(error.to_string()))
    }
}

async fn releases_dir(image_dir: &Path) -> Result<PathBuf, SyncError> {
    let dir = image_dir.join(RELEASES_DIR);
    tokio::fs::create_dir_all(&dir).await?;
    Ok(dir)
}

/// `syncImages`: `.images.lock` around the whole rebuild + activate.
pub struct ImagesSyncOpts {
    pub include_original: bool,
    pub force_check: bool,
}

pub async fn sync_images(
    image_dir: &Path,
    transport: &dyn Transport,
    opts: ImagesSyncOpts,
) -> SyncResult {
    sync_images_with_source(image_dir, transport, opts, &DataSource::default()).await
}

pub async fn sync_images_with_source(
    image_dir: &Path,
    transport: &dyn Transport,
    opts: ImagesSyncOpts,
    source: &DataSource,
) -> SyncResult {
    if let Err(error) = super::source_guard::ensure_async(image_dir, source).await {
        return SyncResult::new(SyncStatus::NoData, None, Some(error));
    }
    if let Err(err) = tokio::fs::create_dir_all(image_dir).await {
        return offline_or_no_data(image_dir, &err.to_string());
    }
    let shard_keys = needed_shard_keys(opts.include_original);
    let lock_dir = image_dir.to_path_buf();
    let locked = super::images_lock::with_images_lease(&lock_dir, |lease| async {
        if let Err(error) = super::source_guard::ensure_async(image_dir, source).await {
            return SyncResult::new(SyncStatus::NoData, None, Some(error));
        }
        sync_images_locked(
            image_dir,
            transport,
            &shard_keys,
            opts.force_check,
            source,
            lease,
        )
        .await
    })
    .await;
    match locked {
        Ok(result) => result,
        Err(err) => offline_or_no_data(image_dir, &err.to_string()),
    }
}

fn latest_images_release(releases: &[Value], prefix: &str, exclude: Option<&str>) -> Option<Value> {
    releases
        .iter()
        .filter(|release| published(release))
        .filter(|release| {
            release["tag_name"].as_str().is_some_and(|tag| {
                tag.starts_with(prefix) && exclude.is_none_or(|excluded| !tag.starts_with(excluded))
            })
        })
        .max_by_key(|release| release["tag_name"].as_str().unwrap_or_default())
        .cloned()
}

async fn sync_images_locked(
    image_dir: &Path,
    transport: &dyn Transport,
    shard_keys: &[String],
    _force_check: bool,
    source: &DataSource,
    lease: std::sync::Arc<std::fs::File>,
) -> SyncResult {
    let Some(releases) = list_releases(transport, source, 10_000).await else {
        return offline_or_no_data(image_dir, "Network unavailable");
    };

    let v2 = latest_images_release(&releases, "images2-", Some("images2-baseline-"));
    let v1 = latest_images_release(&releases, DELTA_PREFIX, Some(BASELINE_PREFIX));
    let active_v2 =
        load_meta(image_dir).is_some_and(|meta| meta["schemaVersion"] == super::images_v2::SCHEMA);
    if let Some(release) = v2 {
        let tag = release["tag_name"].as_str().unwrap_or_default();
        let version = tag.strip_prefix("images2-").unwrap_or_default();
        let v1_version = v1
            .as_ref()
            .and_then(|release| release["tag_name"].as_str())
            .and_then(|tag| tag.strip_prefix(DELTA_PREFIX));
        if active_v2 || v1_version.is_none_or(|v1| version >= v1) {
            return match super::images_v2_sync::run_selected(
                image_dir,
                transport,
                source,
                shard_keys.iter().any(|key| key.ends_with("-original")),
                tag,
                lease,
            )
            .await
            {
                Ok(result) => result,
                Err(error) => offline_or_no_data(image_dir, &error),
            };
        }
    }
    if active_v2 {
        return offline_or_no_data(
            image_dir,
            "No v2 release available; keeping active v2 generation",
        );
    }

    let Some(delta_release) = v1 else {
        return offline_or_no_data(image_dir, "No images delta release found");
    };
    sync_v1(
        image_dir,
        transport,
        source,
        shard_keys,
        delta_release,
        releases,
    )
    .await
}

async fn sync_v1(
    image_dir: &Path,
    transport: &dyn Transport,
    source: &DataSource,
    shard_keys: &[String],
    delta_release: Value,
    releases: Vec<Value>,
) -> SyncResult {
    let tag_version = images_tag_version(delta_release["tag_name"].as_str().unwrap_or_default())
        .expect("filtered delta tag");
    let meta = load_meta(image_dir);
    let gen_dir = active_generation(image_dir);
    let same_shards = same_shards(meta.as_ref(), shard_keys);
    if gen_dir.is_some()
        && same_shards
        && meta.as_ref().and_then(|m| m["currentVersion"].as_str()) == Some(&tag_version)
    {
        return SyncResult::new(SyncStatus::UpToDate, Some(tag_version), None);
    }

    let rel_dir = match releases_dir(image_dir).await {
        Ok(dir) => dir,
        Err(err) => return offline_or_no_data(image_dir, &err.to_string()),
    };
    let (index_bytes, index) =
        match fetch_index(transport, &delta_release, image_dir, &rel_dir).await {
            Ok(pair) => pair,
            Err(result) => return result,
        };
    if index.current_version.is_empty() || index.current_version != tag_version {
        return offline_or_no_data(
            image_dir,
            "index.json currentVersion does not match the latest images delta tag",
        );
    }
    let prior = gen_dir.filter(|_| can_reuse(meta.as_ref(), same_shards, &index));
    let apply_after = if prior.is_some() {
        meta.as_ref()
            .and_then(|m| m["currentVersion"].as_str())
            .expect("reusable version")
    } else {
        &index.baseline_version
    };
    let deltas = match plan_deltas(transport, source, releases, &index, apply_after).await {
        Ok(deltas) => deltas,
        Err(error) => return offline_or_no_data(image_dir, &error),
    };
    let plan = Rebuild {
        index_bytes,
        index,
        prior,
        deltas,
    };
    match plan
        .run(image_dir, &rel_dir, transport, source, shard_keys)
        .await
    {
        Ok(result) => result,
        Err(error) => offline_or_no_data(image_dir, &error.to_string()),
    }
}

pub(super) fn same_shards(meta: Option<&Value>, keys: &[String]) -> bool {
    meta.and_then(|m| m["shardsSynced"].as_array())
        .is_some_and(|groups| {
            groups.len() == keys.len() && keys.iter().all(|key| groups.iter().any(|g| g == key))
        })
}

async fn fetch_index(
    transport: &dyn Transport,
    release: &Value,
    root: &Path,
    rel_dir: &Path,
) -> Result<(Vec<u8>, ImagesIndex), SyncResult> {
    let failed = || offline_or_no_data(root, "Failed to download index.json");
    let url =
        asset_url_with_mirrors(release, INDEX_FILE, &transport.mirrors()).ok_or_else(failed)?;
    let tmp = TempFileGuard::new(rel_dir.join(format!(".index.{}.tmp", random_suffix())));
    transport
        .download_file(&url, tmp.path(), 30_000)
        .await
        .map_err(|_| failed())?;
    let bytes = tokio::fs::read(tmp.path())
        .await
        .map_err(|err| offline_or_no_data(root, &err.to_string()))?;
    drop(tmp);
    tokio::task::spawn_blocking(move || {
        let value: Value =
            serde_json::from_slice(&bytes).map_err(|_| "index.json is unreadable")?;
        let index = parse_index(&value).ok_or("index.json schema mismatch")?;
        Ok((bytes, index))
    })
    .await
    .map_err(|err| offline_or_no_data(root, &err.to_string()))?
    .map_err(|error: &str| SyncResult::new(SyncStatus::NoData, None, Some(error.to_owned())))
}

fn can_reuse(meta: Option<&Value>, same_shards: bool, index: &ImagesIndex) -> bool {
    same_shards
        && meta.is_some_and(|m| {
            m["baselineVersion"] == index.baseline_version
                && m["currentVersion"]
                    .as_str()
                    .is_some_and(|v| v <= index.current_version.as_str())
        })
}

/// Resolve every pending URL before spending the baseline transfer budget.
async fn plan_deltas(
    transport: &dyn Transport,
    source: &DataSource,
    mut releases: Vec<Value>,
    index: &ImagesIndex,
    after: &str,
) -> Result<Vec<(String, String)>, String> {
    let covers_start = |release: &Value| {
        published(release)
            && release["tag_name"]
                .as_str()
                .and_then(images_tag_version)
                .is_some_and(|v| v.as_str() <= after)
    };
    if !releases.iter().any(covers_start) {
        releases = list_releases_paginated(transport, source, covers_start)
            .await
            .ok_or("Release history does not cover the images baseline")?;
    }
    let mirrors = transport.mirrors();
    enumerate_delta_chain(&releases, &index.baseline_version, &index.current_version)
        .ok_or("images delta chain has duplicate versions")?
        .into_iter()
        .filter(|(version, _)| version.as_str() > after)
        .map(|(version, release)| {
            let file = delta_asset_name(&version);
            let url = asset_url_with_mirrors(&release, &file, &mirrors)
                .ok_or_else(|| format!("images delta asset missing: {file}"))?;
            Ok((file, url))
        })
        .collect()
}

struct Rebuild {
    index_bytes: Vec<u8>,
    index: ImagesIndex,
    prior: Option<PathBuf>,
    deltas: Vec<(String, String)>,
}

impl Rebuild {
    async fn run(
        self,
        root: &Path,
        releases: &Path,
        transport: &dyn Transport,
        source: &DataSource,
        keys: &[String],
    ) -> Result<SyncResult, SyncError> {
        let generation = format!(
            "{}-{}",
            version_hash(&self.index.current_version),
            random_suffix()
        );
        let staging = releases.join(format!(".{generation}.tmp"));
        let result = async {
            self.stage(&staging, transport, source, keys).await?;
            verify_variant_hashes(&staging, &self.index, keys)
                .await
                .map_err(SyncError::Message)?;
            self.activate(&staging, root, releases, &generation, keys)
                .await
        }
        .await;
        if result.is_err() {
            let _ = tokio::fs::remove_dir_all(&staging).await;
        }
        result
    }

    async fn stage(
        &self,
        staging: &Path,
        transport: &dyn Transport,
        source: &DataSource,
        keys: &[String],
    ) -> Result<(), SyncError> {
        tokio::fs::create_dir_all(staging).await?;
        if let Some(prior) = self.prior.as_ref() {
            copy_tree(prior, staging).await?;
            let _ = tokio::fs::remove_file(staging.join(INDEX_FILE)).await;
            let _ = tokio::fs::remove_file(staging.join(IMAGES_META)).await;
        } else {
            let tag = format!("{BASELINE_PREFIX}{}", self.index.baseline_version);
            for key in keys {
                if let Some(file) = self.index.shards.get(key).filter(|file| !file.is_empty()) {
                    fetch_overlay(
                        staging,
                        staging.join(format!(".{key}.zip")),
                        transport,
                        file,
                        &source.download_url(&tag, file),
                    )
                    .await?;
                }
            }
        }
        for (file, url) in &self.deltas {
            fetch_overlay(staging, staging.join(".delta.zip"), transport, file, url).await?;
        }
        Ok(())
    }

    async fn activate(
        self,
        staging: &Path,
        root: &Path,
        releases: &Path,
        generation: &str,
        keys: &[String],
    ) -> Result<SyncResult, SyncError> {
        let mut meta = generation_meta(
            &self.index.baseline_version,
            &self.index.current_version,
            keys,
        );
        tokio::fs::write(staging.join(INDEX_FILE), &self.index_bytes).await?;
        save_meta(staging, &meta)?;
        let activated = releases.join(generation);
        let _ = tokio::fs::remove_dir_all(&activated).await;
        tokio::fs::rename(staging, &activated).await?;
        meta["generation_root"] =
            Value::String(pathdiff_rel(root, &activated).unwrap_or_else(|| ".".to_string()));
        save_meta(root, &meta)?;
        prune_old_trees(
            releases,
            &std::collections::HashSet::from([activated]),
            super::images_meta::RETENTION_MS as u128,
            true,
        );
        Ok(SyncResult::new(
            SyncStatus::Updated,
            Some(self.index.current_version),
            None,
        ))
    }
}

async fn fetch_overlay(
    staging: &Path,
    zip: PathBuf,
    transport: &dyn Transport,
    file: &str,
    url: &str,
) -> Result<(), SyncError> {
    let zip = TempFileGuard::new(zip);
    transport
        .download_file(url, zip.path(), 900_000)
        .await
        .map_err(|e| SyncError::message(format!("{e} downloading {file}")))?;
    let staging = staging.to_path_buf();
    let zip_path = zip.path().to_path_buf();
    tokio::task::spawn_blocking(move || safe_extract_zip(&zip_path, &staging))
        .await
        .map_err(|e| SyncError::message(e.to_string()))??;
    Ok(())
}

fn delta_asset_name(version: &str) -> String {
    format!("{DELTA_ASSET_PREFIX}{version}.zip")
}

fn pathdiff_rel(from: &Path, to: &Path) -> Option<String> {
    let abs_from = std::fs::canonicalize(from).ok()?;
    let abs_to = std::fs::canonicalize(to).ok()?;
    let rel = pathdiff_rel_impl(&abs_from, &abs_to)?;
    Some(rel.replace('\\', "/"))
}

/// Minimal `path.relative` for two absolute paths.
fn pathdiff_rel_impl(from: &Path, to: &Path) -> Option<String> {
    let f: Vec<_> = from.components().collect();
    let t: Vec<_> = to.components().collect();
    let mut common = 0;
    while common < f.len() && common < t.len() && f[common] == t[common] {
        common += 1;
    }
    let mut parts: Vec<String> = Vec::new();
    for _ in common..f.len() {
        parts.push("..".to_string());
    }
    for c in &t[common..] {
        parts.push(c.as_os_str().to_string_lossy().into_owned());
    }
    if parts.is_empty() {
        return Some(".".to_string());
    }
    Some(parts.join("/"))
}

/// `cp(src, dst, {recursive: true})` — full-tree copy of the prior
/// generation into staging (fast path). Async recursion is boxed per level.
async fn copy_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
    tokio::fs::create_dir_all(dst).await?;
    let mut entries = tokio::fs::read_dir(src).await?;
    while let Some(entry) = entries.next_entry().await? {
        let file_type = entry.file_type().await?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if file_type.is_dir() {
            Box::pin(copy_tree(&from, &to)).await?;
        } else {
            tokio::fs::copy(&from, &to).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn release(tag: &str, created: &str) -> Value {
        json!({ "tag_name": tag, "created_at": created })
    }

    #[test]
    fn reuse_requires_matching_baseline_groups_and_no_rollback() {
        let index = ImagesIndex {
            current_version: "c".into(),
            baseline_version: "a".into(),
            artworks: Default::default(),
            shards: Default::default(),
        };
        let meta = generation_meta("a", "b", &needed_shard_keys(false));
        assert!(can_reuse(
            Some(&meta),
            same_shards(Some(&meta), &needed_shard_keys(false)),
            &index
        ));
        assert!(!can_reuse(
            Some(&meta),
            same_shards(Some(&meta), &needed_shard_keys(true)),
            &index
        ));
        for meta in [
            generation_meta("a", "d", &[]),
            generation_meta("b", "b", &[]),
        ] {
            assert!(!can_reuse(Some(&meta), true, &index));
        }
    }

    #[test]
    fn tag_versions_and_shards() {
        assert_eq!(
            images_tag_version("images-baseline-26-01-01-00-00-00_a"),
            Some("26-01-01-00-00-00_a".to_string())
        );
        assert_eq!(
            images_tag_version("images-26-10-08-04-51-28_b"),
            Some("26-10-08-04-51-28_b".to_string())
        );
        assert_eq!(images_tag_version("data-26-10-08"), None);
        assert_eq!(needed_shard_keys(false).len(), 4);
        assert_eq!(needed_shard_keys(true).len(), 6);
        assert!(needed_shard_keys(true).contains(&"chararts-original".to_string()));
    }

    #[test]
    fn latest_by_prefix_excludes_baseline() {
        let releases = vec![
            release(
                "images-baseline-26-01-01-00-00-00_a",
                "2026-10-01T00:00:00Z",
            ),
            release("images-26-10-08-04-51-28_b", "2026-10-08T05:00:00Z"),
            release("images-26-10-09-04-51-28_c", "2026-10-09T05:00:00Z"),
            release("data-26-10-09-00-00-00", "2026-10-09T06:00:00Z"),
        ];
        let latest =
            latest_images_release(&releases, "images-", Some("images-baseline-")).expect("found");
        assert_eq!(
            latest.get("tag_name").and_then(|t| t.as_str()),
            Some("images-26-10-09-04-51-28_c")
        );
        assert!(latest_images_release(&releases, "nope-", None).is_none());
    }

    #[test]
    fn delta_chain_enumeration_and_duplicates() {
        let releases = vec![
            release("images-baseline-26-01-01-00-00-00_a", "t0"),
            release("images-26-06-01-00-00-00_m", "t1"),
            release("images-26-07-01-00-00-00_n", "t2"),
            json!({"tag_name":"images-26-06-01-00-00-00_m", "draft": true}),
            json!({"tag_name":"images-26-07-01-00-00-00_n", "prerelease": true}),
            release("images-26-12-01-00-00-00_z", "t3"), // > current: excluded
        ];
        let chain = enumerate_delta_chain(&releases, "26-01-01-00-00-00_a", "26-07-01-00-00-00_n")
            .expect("chain");
        assert_eq!(chain.len(), 2);
        assert_eq!(chain[0].0, "26-06-01-00-00-00_m");

        // Duplicate versions fail closed.
        let dup = vec![
            release("images-26-06-01-00-00-00_m", "t1"),
            release("images-26-06-01-00-00-00_m", "t2"),
        ];
        assert!(
            enumerate_delta_chain(&dup, "26-01-01-00-00-00_a", "26-07-01-00-00-00_n").is_none()
        );
    }

    #[test]
    fn pathdiff_relative_like_ts() {
        let base = Path::new("/data/images");
        let gen = Path::new("/data/images/.releases/abcd-1234");
        assert_eq!(pathdiff_rel_impl(base, gen).unwrap(), ".releases/abcd-1234");
        assert_eq!(pathdiff_rel_impl(base, base).unwrap(), ".");
    }
}
