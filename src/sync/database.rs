//! SQLite-only game data discovery, transfer, validation and activation.
use super::{
    database_io as io,
    database_manifest::DatabaseManifest,
    discovery,
    signature::{signature_asset_name, SignaturePolicy, VerifyContext},
    transport::Transport,
};
use crate::{
    config::{DataSource, ValidationMode},
    storage::database,
};
use std::{fs::OpenOptions, path::Path, sync::Arc, time::Duration};

pub async fn sync(transport: &dyn Transport, root: &Path) -> Result<bool, String> {
    sync_with_mode(transport, root, ValidationMode::Normal).await
}

/// Sync using the process startup validation policy.
pub async fn sync_with_mode(
    transport: &dyn Transport,
    root: &Path,
    mode: ValidationMode,
) -> Result<bool, String> {
    sync_with_source(transport, root, mode, &DataSource::default()).await
}

pub async fn sync_with_source(
    transport: &dyn Transport,
    root: &Path,
    mode: ValidationMode,
    source: &DataSource,
) -> Result<bool, String> {
    let policy = SignaturePolicy::resolve(source.is_default(), None)?;
    sync_with_policy(transport, root, mode, source, &policy).await
}

pub async fn sync_with_policy(
    transport: &dyn Transport,
    root: &Path,
    mode: ValidationMode,
    source: &DataSource,
    policy: &SignaturePolicy,
) -> Result<bool, String> {
    super::source_guard::ensure_async(root, source).await?;
    std::fs::create_dir_all(root).map_err(|e| e.to_string())?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join("sync.lock"))
        .map_err(|e| e.to_string())?;
    if super::control::current().is_some() {
        super::control::lock_async(&lock, Duration::ZERO).await?;
    } else {
        lock.try_lock()
            .map_err(|e| format!("SQLite sync locked: {e}"))?;
    }
    let lock = Arc::new(lock);
    super::source_guard::ensure_async(root, source).await?;
    io::clean_staging(root);
    let releases = discovery::list_releases(transport, source, 30_000)
        .await
        .ok_or("SQLite release discovery failed")?;
    let release = discovery::latest_data_release(&releases)
        .map_err(|e| e.to_string())?
        .ok_or("No data release")?;
    let tag = release["tag_name"]
        .as_str()
        .ok_or("Missing data release tag")?;
    let version = discovery::parse_data_tag(tag).ok_or("Invalid data release tag")?;
    let mirrors = transport.mirrors();
    let manifest_url = discovery::asset_url_with_mirrors(&release, "manifest.json", &mirrors)
        .ok_or("SQLite release has no manifest")?;
    let value = match policy {
        SignaturePolicy::Required(keyring) => {
            let sig_name = signature_asset_name("manifest.json");
            let sig_url =
                match discovery::resolve_asset_url_with_mirrors(&release, &sig_name, &mirrors) {
                    discovery::AssetUrlStatus::Found(url) => url,
                    discovery::AssetUrlStatus::Missing => {
                        return Err("SQLite release is missing manifest.json.sig".into())
                    }
                    discovery::AssetUrlStatus::Rejected => {
                        return Err("SQLite release has untrusted manifest.json.sig URL".into())
                    }
                };
            let ctx = VerifyContext {
                expected_tag: tag,
                expected_file: "manifest.json",
            };
            let (bytes, _verified) = super::release::fetch_verified_signed_bytes(
                transport,
                &manifest_url,
                &sig_url,
                &ctx,
                keyring,
                30_000,
                super::release::MAX_MANIFEST_BYTES,
            )
            .await?;
            serde_json::from_slice(&bytes)
                .map_err(|_| "SQLite manifest is invalid JSON".to_string())?
        }
        SignaturePolicy::DisabledCustomSource => transport
            .fetch_json(&manifest_url, 30_000)
            .await
            .map_err(|e| e.to_string())?,
    };
    let manifest = DatabaseManifest::from_release(&value, &version.version_id, version.revision)?;
    let check_root = root.to_owned();
    let check_manifest = manifest.clone();
    let check_lock = Arc::clone(&lock);
    match tokio::task::spawn_blocking(move || {
        let _lock = check_lock;
        prepare(&check_root, &check_manifest, mode)
    })
    .await
    .map_err(|e| e.to_string())??
    {
        Prepared::Ready(updated) => return Ok(updated),
        Prepared::Download => (),
    };
    let stage = io::Staging(root.join(format!(
        "{}{}",
        io::STAGE_PREFIX,
        uuid::Uuid::new_v4().simple()
    )));
    std::fs::create_dir(&stage.0).map_err(|e| e.to_string())?;
    let compressed = stage.0.join("data.sqlite.gz");
    let url = discovery::asset_url_with_mirrors(&release, &manifest.asset, &mirrors)
        .ok_or("SQLite release asset missing")?;
    let total_budget_secs = 600_u64.saturating_mul((mirrors.len() as u64).saturating_add(1));
    let stats = tokio::time::timeout(
        Duration::from_secs(total_budget_secs),
        transport.download_limited(&url, &compressed, 600_000, manifest.compressed_size),
    )
    .await
    .map_err(|_| "SQLite download timed out")?
    .map_err(|e| e.to_string())?;
    if stats.bytes != manifest.compressed_size || stats.sha256 != manifest.compressed_sha256 {
        return Err("SQLite compressed download size/SHA-256 mismatch".into());
    }

    // The worker owns the stage and cross-process lock. Dropping the async
    // request cannot remove its input or permit a second publisher mid-commit.
    let root = root.to_owned();
    tokio::task::spawn_blocking(move || {
        let _lock = lock;
        let stage = stage;
        let decoded = stage.0.join("data.sqlite");
        io::decode(&stage.0.join("data.sqlite.gz"), &decoded, &manifest)?;
        let current = io::publish(&root, &decoded, &manifest, mode)?;
        io::prune(&root, &current);
        Ok::<_, String>(())
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(true)
}

enum Prepared {
    Ready(bool),
    Download,
}

fn prepare(
    root: &Path,
    manifest: &DatabaseManifest,
    mode: ValidationMode,
) -> Result<Prepared, String> {
    let (previous, repair_active) = match database::active(root) {
        Ok(pointer) => (pointer, false),
        Err(error) => {
            crate::log_warn(&format!("Repairing invalid SQLite pointer: {error}"));
            let previous = std::fs::read_to_string(root.join(database::PREVIOUS))
                .ok()
                .and_then(|text| database::ActiveDatabase::parse(&text).ok());
            (previous, true)
        }
    };
    if let Some(previous) = &previous {
        let local = (previous.source_version.as_str(), previous.revision);
        if local > manifest.generation() {
            return Err("SQLite release downgrade rejected".into());
        }
        if local == manifest.generation() && previous.sha256 != manifest.sha256 {
            return Err(
                "same SQLite generation has a different digest; publish a new revision".into(),
            );
        }
        if previous.sha256 == manifest.sha256
            && io::verify(&previous.path(root), manifest, mode, false).is_ok()
        {
            if repair_active {
                io::activate(root, previous)?;
            }
            io::prune(root, previous);
            return Ok(Prepared::Ready(repair_active));
        }
    }
    if let Some(path) = io::cached(root, manifest, mode) {
        let pointer = database::ActiveDatabase {
            file_name: path
                .file_name()
                .and_then(|p| p.to_str())
                .ok_or("Invalid cache path")?
                .into(),
            source_version: manifest.source_version.clone(),
            revision: manifest.publication_revision,
            sha256: manifest.sha256.clone(),
        };
        io::activate(root, &pointer)?;
        io::prune(root, &pointer);
        return Ok(Prepared::Ready(true));
    }
    Ok(Prepared::Download)
}
