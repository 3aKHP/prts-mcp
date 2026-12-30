//! Artwork metadata publication and compatibility exports for readers.
use super::primitives::{
    atomic_write_json, atomic_write_json_async, atomic_write_json_existing_dir_async,
};
use super::types::SyncError;
pub use crate::contracts::images::{
    parse_index, ArtworkEntry, ImagesIndex, VariantMeta, SCHEMA_VERSION, VARIANT_ORDER,
};
pub use crate::storage::images::{active_generation, load_meta, meta_path, IMAGES_META};
use serde_json::{json, Value};
use std::path::Path;

pub const RETENTION_MS: u64 = 24 * 60 * 60 * 1000;

pub fn save_meta(root: &Path, meta: &Value) -> Result<(), SyncError> {
    atomic_write_json(&meta_path(root), meta)
}

pub(crate) async fn save_meta_async(root: &Path, meta: Value) -> Result<(), SyncError> {
    atomic_write_json_async(meta_path(root), meta).await
}

pub(crate) async fn save_meta_existing_dir_async(
    root: &Path,
    meta: Value,
) -> Result<(), SyncError> {
    atomic_write_json_existing_dir_async(meta_path(root), meta).await
}

/// `versionHash`: sha256(version) hex, first 16 chars.
pub fn version_hash(version: &str) -> String {
    let digest = crate::storage::digest::hash_bytes(version.as_bytes());
    digest[..16].to_string()
}

/// The generation-meta fields written inside a generation dir (no
/// generation_root) and, with `generation_root`, at the images root.
pub fn generation_meta(
    baseline_version: &str,
    current_version: &str,
    shard_keys: &[String],
) -> Value {
    json!({
        "schemaVersion": SCHEMA_VERSION,
        "baselineVersion": baseline_version,
        "currentVersion": current_version,
        "shardsSynced": shard_keys,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meta_pointer_round_trip_and_containment() {
        let root = std::env::temp_dir().join(format!("prts-imgmeta-{}", uuid::Uuid::new_v4()));
        let dir = root.join("images");
        assert_eq!(active_generation(&dir), None);

        let gen = dir.join(".releases/gen-1");
        std::fs::create_dir_all(&gen).unwrap();
        std::fs::write(gen.join("index.json"), "{}").unwrap();
        save_meta(
            &dir,
            &json!({
                "schemaVersion": SCHEMA_VERSION,
                "baselineVersion": "b",
                "currentVersion": "c",
                "shardsSynced": ["chararts-large"],
                "generation_root": ".releases/gen-1",
            }),
        )
        .unwrap();
        assert_eq!(
            active_generation(&dir),
            Some(std::fs::canonicalize(&gen).unwrap())
        );

        // An otherwise valid generation outside the image directory is rejected.
        std::fs::create_dir(root.join("elsewhere")).unwrap();
        std::fs::write(root.join("elsewhere/index.json"), "{}").unwrap();
        save_meta(&dir, &json!({"generation_root": "../elsewhere"})).unwrap();
        assert_eq!(active_generation(&dir), None);
        // A generation without index.json is not active.
        save_meta(&dir, &json!({"generation_root": ".releases/none"})).unwrap();
        assert_eq!(active_generation(&dir), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn generation_and_index_symlinks_cannot_escape() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!("prts-imglinks-{}", uuid::Uuid::new_v4()));
        let dir = root.join("images");
        let outside = root.join("elsewhere");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("index.json"), "{}").unwrap();
        std::fs::create_dir(&dir).unwrap();
        let gen = dir.join("gen");
        symlink(&outside, &gen).unwrap();
        save_meta(&dir, &json!({"generation_root": "gen"})).unwrap();
        assert_eq!(active_generation(&dir), None);

        std::fs::remove_file(&gen).unwrap();
        std::fs::create_dir(&gen).unwrap();
        std::fs::write(dir.join("sibling.json"), "{}").unwrap();
        symlink(dir.join("sibling.json"), gen.join("index.json")).unwrap();
        assert_eq!(active_generation(&dir), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn version_hash_is_sixteen_hex_chars() {
        assert_eq!(version_hash("abc"), "ba7816bf8f01cfea");
    }
}
