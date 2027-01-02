//! v2 image synchronization with verified reuse and atomic generation activation.
use super::{images_meta, transport::Transport};
use crate::config::DataSource;
use crate::contracts::images::INDEX_FILE;
use crate::storage::generation::RELEASES_DIR;
use crate::storage::images::{
    active_generation_for_sync, generation_index, read_index_bytes, validate_variant_meta,
    MAX_ARTWORK_INDEX_BYTES,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::images_meta::ImagesIndex;
use super::images_v2::{flat, Manifest as Index, Part};
use super::images_v2_io::{
    blocking, checked_archive, cleanup_old, cleanup_staging, extract, reuse_png, Candidate,
};
use super::primitives::TempFileGuard;
use super::types::{SyncResult, SyncStatus};

const MAX_CHAIN_HOPS: usize = 128;
type Files = BTreeMap<String, (u64, String)>;

struct PlannedPart {
    tag: String,
    part: Part,
    outputs: BTreeSet<String>,
}

struct Session<'a> {
    root: &'a Path,
    transport: &'a dyn Transport,
    source: &'a DataSource,
    lease: Arc<std::fs::File>,
    keys: Vec<String>,
}

struct Stage {
    path: PathBuf,
    name: String,
    candidate: Mutex<Candidate>,
    expected: Files,
    preserved: BTreeSet<String>,
}

/// Delta parts collected from the target version back towards the baseline.
struct Chain {
    deltas: Vec<(String, Vec<Part>)>,
    previous: Option<String>,
    newer: String,
}
impl Chain {
    fn new(index: &Index) -> Self {
        Self {
            deltas: vec![(index.current_version.clone(), index.delta_parts.clone())],
            previous: index.previous_version.clone(),
            newer: index.current_version.clone(),
        }
    }
    /// Walk to the baseline, or stop before fetching `stop`; a stopped walk can resume.
    async fn walk(
        &mut self,
        session: &Session<'_>,
        index: &Index,
        stop: Option<&str>,
    ) -> Result<(), String> {
        while self.newer != index.baseline_version {
            let version = self.previous.clone().ok_or("broken predecessor chain")?;
            if version >= self.newer || version < index.baseline_version {
                return Err("invalid predecessor order".into());
            }
            if stop == Some(version.as_str()) {
                return Ok(());
            }
            // The target occupies slot zero. Keep the same hop budget when
            // resuming the walk after an incomplete incremental reuse.
            if self.deltas.len() > MAX_CHAIN_HOPS {
                return Err("image predecessor chain exceeds hop limit".into());
            }
            let (_, prior, _) = session.read_index(&format!("images2-{version}")).await?;
            if prior.baseline_version != index.baseline_version
                || prior.baseline_parts != index.baseline_parts
            {
                return Err("baseline drift".into());
            }
            self.deltas.push((version.clone(), prior.delta_parts));
            self.previous = prior.previous_version;
            self.newer = version;
        }
        Ok(())
    }
}

/// Caller holds the shared v1/v2 image activation lock.
///
/// Retired from automatic discovery in `images_sync` per ADR-0032; retained as
/// a dormant module while local read-only v2 compatibility remains supported.
pub async fn run_selected(
    root: &Path,
    transport: &dyn Transport,
    source: &DataSource,
    original: bool,
    latest: &str,
    lease: Arc<std::fs::File>,
) -> Result<SyncResult, String> {
    super::source_guard::ensure_async(root, source).await?;
    let session = Session {
        root,
        transport,
        source,
        lease,
        keys: super::images_sync::needed_shard_keys(original),
    };
    let (active, meta) = session.recover().await?;
    let same_source = meta
        .as_ref()
        .is_some_and(|m| m["sourceRepo"] == source.slug());
    let same_groups = super::images_sync::same_shards(meta.as_ref(), &session.keys);
    let version = latest.strip_prefix("images2-").ok_or("invalid image tag")?;
    // The pointer's version floor survives loss of the generation index.
    let local_version = meta
        .as_ref()
        .filter(|m| same_source && m["schemaVersion"] == super::images_v2::SCHEMA)
        .and_then(|m| m["currentVersion"].as_str());
    if local_version.is_some_and(|current| current > version) {
        return Err("refusing image version downgrade".into());
    }
    if active.is_some() && same_groups && local_version == Some(version) {
        return Ok(SyncResult::new(
            SyncStatus::UpToDate,
            Some(version.into()),
            None,
        ));
    }

    let (index_bytes, index, target) = session.read_index(latest).await?;
    let (active, prior) = blocking(&session.lease, move || Ok(reuse_source(active))).await?;
    let from = incremental_from(prior, &index, same_source, same_groups)?;
    let mut chain = Chain::new(&index);
    if let Some(stop) = from.as_deref() {
        chain.walk(&session, &index, Some(stop)).await?;
    }
    let stage = session.prepare(active, target, original).await?;
    let result = async {
        let incremental = from.is_some() && stage.covered_by(&chain, &session.keys);
        if !incremental {
            chain.walk(&session, &index, None).await?;
        }
        let work = stage.plan(chain, &index, incremental, &session.keys);
        session.fetch_and_verify(&stage, work).await?;
        session.activate(stage.clone(), index_bytes, index).await
    }
    .await;
    blocking(&session.lease, move || {
        stage.candidate.lock().unwrap().cleanup();
        Ok(())
    })
    .await?;
    result
}

/// Valid v1 generations can supply verified files but never a v2 chain anchor.
fn reuse_source(active: Option<PathBuf>) -> (Option<PathBuf>, Option<Index>) {
    let Some(value) = active
        .as_deref()
        .and_then(|path| generation_index(path).ok())
    else {
        return (None, None);
    };
    if value["schemaVersion"] == images_meta::SCHEMA_VERSION
        && images_meta::parse_index(&value).is_some()
    {
        return (active, None);
    }
    match super::images_v2::parse(&value) {
        Ok((prior, _)) => (active, Some(prior)),
        Err(_) => (None, None),
    }
}

fn incremental_from(
    prior: Option<Index>,
    index: &Index,
    same_source: bool,
    same_groups: bool,
) -> Result<Option<String>, String> {
    let Some(prior) = prior.filter(|_| same_source) else {
        return Ok(None);
    };
    if prior.current_version > index.current_version {
        return Err("refusing image version downgrade".into());
    }
    Ok((same_groups
        && prior.baseline_version == index.baseline_version
        && prior.baseline_parts == index.baseline_parts
        && prior.current_version < index.current_version)
        .then_some(prior.current_version))
}

impl Stage {
    // Deltas suffice only if every other target was successfully reused.
    fn covered_by(&self, chain: &Chain, keys: &[String]) -> bool {
        let produced: BTreeSet<_> = chain
            .deltas
            .iter()
            .flat_map(|(_, parts)| parts)
            .filter(|part| keys.contains(&part.group))
            .flat_map(|part| part.members.keys())
            .collect();
        self.expected
            .keys()
            .all(|name| self.preserved.contains(name) || produced.contains(name))
    }

    fn plan(
        &self,
        chain: Chain,
        index: &Index,
        incremental: bool,
        keys: &[String],
    ) -> Vec<PlannedPart> {
        let mut work = Vec::new();
        let mut add = |tag: String, parts: Vec<Part>| {
            for part in parts {
                if keys.contains(&part.group)
                    && part.members.keys().any(|name| {
                        self.expected.contains_key(name) && !self.preserved.contains(name)
                    })
                {
                    work.push(PlannedPart {
                        tag: tag.clone(),
                        part,
                        outputs: BTreeSet::new(),
                    });
                }
            }
        };
        if !incremental {
            add(
                format!("images2-baseline-{}", index.baseline_version),
                index.baseline_parts.clone(),
            );
        }
        for (version, parts) in chain.deltas.into_iter().rev() {
            add(format!("images2-{version}"), parts);
        }
        // Claim each target once, newest part first. Superseded members still
        // participate in archive verification but must never be staged as PNGs.
        let mut pending: BTreeSet<_> = self
            .expected
            .keys()
            .filter(|name| !self.preserved.contains(*name))
            .collect();
        for planned in work.iter_mut().rev() {
            planned.outputs = planned
                .part
                .members
                .keys()
                .filter(|name| pending.remove(*name))
                .cloned()
                .collect();
        }
        work
    }

    fn verify(&self, written: &Files) -> Result<(), String> {
        for (name, target) in &self.expected {
            if !self.preserved.contains(name) && written.get(name) != Some(target) {
                return Err(format!("target mismatch: {name}"));
            }
        }
        Ok(())
    }
}

impl Session<'_> {
    async fn recover(&self) -> Result<(Option<PathBuf>, Option<Value>), String> {
        let root = self.root.to_owned();
        blocking(&self.lease, move || {
            let stale = root.join(".index.tmp");
            if let Err(e) = std::fs::remove_file(stale) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    return Err(e.to_string());
                }
            }
            cleanup_staging(&root.join(RELEASES_DIR))?;
            cleanup_old(&root);
            Ok((
                active_generation_for_sync(&root),
                images_meta::load_meta(&root),
            ))
        })
        .await
    }

    async fn read_index(&self, tag: &str) -> Result<(Vec<u8>, Index, ImagesIndex), String> {
        flat(tag)?;
        let tmp = TempFileGuard::new(self.root.join(".index.tmp"));
        let url = self.source.download_url(tag, INDEX_FILE);
        self.transport
            .download_file_limited(&url, tmp.path(), 900_000, MAX_ARTWORK_INDEX_BYTES)
            .await
            .map_err(|e| e.to_string())?;
        let tag = tag.to_owned();
        blocking(&self.lease, move || {
            let bytes =
                read_index_bytes(std::fs::File::open(tmp.path()).map_err(|e| e.to_string())?)?;
            drop(tmp);
            let value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
            let (index, view) = super::images_v2::parse(&value)?;
            if tag != format!("images2-{}", index.current_version) {
                return Err("v2 index identity mismatch".into());
            }
            Ok((bytes, index, view))
        })
        .await
    }

    async fn prepare(
        &self,
        active: Option<PathBuf>,
        target: ImagesIndex,
        original: bool,
    ) -> Result<Arc<Stage>, String> {
        let rel = self.root.join(RELEASES_DIR);
        let lease = self.lease.clone();
        blocking(&self.lease, move || {
            std::fs::create_dir_all(&rel).map_err(|e| e.to_string())?;
            let name = format!("v2-{}", super::primitives::random_suffix());
            let path = rel.join(format!(".{name}.tmp"));
            std::fs::create_dir(&path).map_err(|e| e.to_string())?;
            let candidate = Mutex::new(Candidate(Some(path.clone()), lease));
            let mut expected = Files::new();
            for entry in target.artworks.into_values() {
                for (tier, v) in entry.variants {
                    if original || tier != "original" {
                        validate_variant_meta(&v)?;
                        expected.insert(v.file, (v.bytes as u64, v.sha256));
                    }
                }
            }
            let mut preserved = BTreeSet::new();
            if let Some(prior) = active {
                for (file, (bytes, hash)) in &expected {
                    if reuse_png(&prior.join(file), *bytes, hash, &path.join(file)) {
                        preserved.insert(file.clone());
                    }
                }
            }
            Ok(Arc::new(Stage {
                path,
                name,
                candidate,
                expected,
                preserved,
            }))
        })
        .await
    }

    async fn fetch_and_verify(
        &self,
        stage: &Arc<Stage>,
        work: Vec<PlannedPart>,
    ) -> Result<(), String> {
        let cache = self.root.join(".v2-cache");
        let wanted = work.iter().map(|item| item.part.sha256.clone()).collect();
        blocking(&self.lease, move || prune_cache(&cache, &wanted)).await?;
        let mut written = Files::new();
        for PlannedPart { tag, part, outputs } in work {
            let archive = self.fetch_part(&tag, &part).await?;
            let stage = stage.clone();
            let extracted = blocking(&self.lease, move || {
                extract(&archive, &part, &stage.path, &outputs)
            })
            .await?;
            written.extend(extracted);
        }
        stage.verify(&written)
    }

    async fn fetch_part(&self, tag: &str, part: &Part) -> Result<PathBuf, String> {
        let cache = self.root.join(".v2-cache");
        let archive = cache.join(&part.sha256);
        let path = archive.clone();
        let bytes = part.bytes;
        let hash = part.sha256.clone();
        if blocking(&self.lease, move || {
            Ok(checked_archive(&path, bytes, &hash))
        })
        .await?
        {
            return Ok(archive);
        }
        let mut tmp = TempFileGuard::new(cache.join(format!("{}.tmp", part.sha256)));
        self.transport
            .download_file_limited(
                &self.source.download_url(tag, &part.file),
                tmp.path(),
                900_000,
                bytes,
            )
            .await
            .map_err(|e| e.to_string())?;
        let hash = part.sha256.clone();
        blocking(&self.lease, move || {
            if !checked_archive(tmp.path(), bytes, &hash) {
                return Err("ZIP digest mismatch".into());
            }
            std::fs::rename(tmp.path(), &archive).map_err(|e| e.to_string())?;
            tmp.disarm();
            Ok(archive)
        })
        .await
    }

    async fn activate(
        &self,
        prepared: Arc<Stage>,
        index_bytes: Vec<u8>,
        index: Index,
    ) -> Result<SyncResult, String> {
        let root = self.root.to_owned();
        let slug = self.source.slug();
        let keys = self.keys.clone();
        blocking(&self.lease, move || {
            let rel = root.join(RELEASES_DIR);
            let cache = root.join(".v2-cache");
            let stage = &prepared.path;
            let name = &prepared.name;
            let candidate = &prepared.candidate;
            std::fs::write(stage.join(INDEX_FILE), index_bytes).map_err(|e| e.to_string())?;
            let mut meta = images_meta::generation_meta(
                &index.baseline_version,
                &index.current_version,
                &keys,
            );
            meta["schemaVersion"] = json!(super::images_v2::SCHEMA);
            meta["sourceRepo"] = json!(slug);
            images_meta::save_meta(stage, &meta).map_err(|e| e.to_string())?;
            std::fs::rename(stage, rel.join(name)).map_err(|e| e.to_string())?;
            candidate.lock().unwrap().0 = Some(rel.join(name));

            meta["generation_root"] = json!(format!("{RELEASES_DIR}/{name}"));
            images_meta::save_meta(&root, &meta).map_err(|e| e.to_string())?;
            candidate.lock().unwrap().0 = None;
            // Keep failed-transfer cache for resume, release it only after activation.
            if let Err(error) = std::fs::remove_dir_all(&cache) {
                eprintln!("Images v2 cache cleanup: {error}");
            }
            super::primitives::prune_old_trees(
                &rel,
                &std::collections::HashSet::from([rel.join(name)]),
                images_meta::RETENTION_MS as u128,
                true,
            );
            Ok(SyncResult::new(
                SyncStatus::Updated,
                Some(index.current_version),
                None,
            ))
        })
        .await
    }
}

fn prune_cache(cache: &Path, wanted: &BTreeSet<String>) -> Result<(), String> {
    std::fs::create_dir_all(cache).map_err(|e| e.to_string())?;
    for entry in std::fs::read_dir(cache).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if entry.file_type().map_err(|e| e.to_string())?.is_file()
            && !wanted.contains(name.strip_suffix(".tmp").unwrap_or(&name))
        {
            std::fs::remove_file(entry.path()).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incremental_plan_requires_same_lineage_and_rejects_downgrades() {
        let index = Index {
            schema_version: super::super::images_v2::SCHEMA.into(),
            baseline_version: "a".into(),
            current_version: "c".into(),
            previous_version: Some("b".into()),
            baseline_parts: Vec::new(),
            delta_parts: Vec::new(),
        };
        let mut prior = index.clone();
        prior.current_version = "b".into();
        assert_eq!(
            incremental_from(Some(prior.clone()), &index, true, true)
                .unwrap()
                .as_deref(),
            Some("b")
        );
        assert_eq!(
            incremental_from(Some(prior.clone()), &index, true, false).unwrap(),
            None
        );
        prior.current_version = "d".into();
        assert!(incremental_from(Some(prior.clone()), &index, true, true).is_err());
        assert_eq!(
            incremental_from(Some(prior), &index, false, true).unwrap(),
            None
        );
    }
}
