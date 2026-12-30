//! Read-only artwork generation pointers.
use crate::contracts::images::INDEX_FILE;
use serde_json::Value;
use std::path::{Path, PathBuf};

pub const IMAGES_META: &str = ".images_meta.json";

pub fn meta_path(root: &Path) -> PathBuf {
    root.join(IMAGES_META)
}

/// `loadMeta`: object root or None.
pub fn load_meta(root: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(meta_path(root)).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    if value.is_object() {
        Some(value)
    } else {
        None
    }
}

pub(crate) fn contained_path(root: &Path, path: &Path) -> Option<PathBuf> {
    let root = root.canonicalize().ok()?;
    let path = path.canonicalize().ok()?;
    path.starts_with(root).then_some(path)
}

/// `activeGeneration`: `generation_root` containment + the generation must be
/// a directory carrying index.json.
pub fn active_generation(image_dir: &Path) -> Option<PathBuf> {
    let meta = load_meta(image_dir)?;
    let rel = meta.get("generation_root")?.as_str()?;
    if rel.is_empty()
        || Path::new(rel).components().any(|c| {
            !matches!(
                c,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        })
    {
        return None;
    }
    let gen = contained_path(image_dir, &image_dir.join(rel))?;
    if !gen.is_dir() {
        return None;
    }
    let index = std::fs::canonicalize(gen.join(INDEX_FILE)).ok()?;
    if !index.starts_with(&gen) || !index.is_file() {
        return None;
    }
    Some(gen)
}
