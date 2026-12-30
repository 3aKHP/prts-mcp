//! Artwork generation pointers and the shared admission rules for local artwork.
use super::identity::{file_token, path_token};
use crate::contracts::images::{VariantMeta, INDEX_FILE};
use serde_json::Value;
use std::{
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
};

// Original-resolution artwork has a separate budget from remote Wiki responses.
pub(crate) const MAX_ARTWORK_INDEX_BYTES: u64 = 64 * 1024 * 1024;
pub(crate) const MAX_ARTWORK_PNG_BYTES: u64 = 32 * 1024 * 1024;
pub(crate) const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// Keep the normalized request and opened identity for a post-read check.
struct ContainedFile {
    file: File,
    requested: PathBuf,
    token: String,
}

fn contained_file(gen_dir: &Path, name: &str) -> Option<ContainedFile> {
    let requested = super::DirectoryStore::new(gen_dir).resolve(name).ok()?;
    let path = contained_path(gen_dir, &requested)?;
    if !path.is_file() {
        return None;
    }
    let token = path_token(&path)?;
    let file = File::open(&path).ok()?;
    if file_token(&file)? != token || contained_path(gen_dir, &requested)? != path {
        return None;
    }
    Some(ContainedFile {
        file,
        requested,
        token,
    })
}

/// Check the length before allocation, and enforce it again if the file grows.
pub(crate) fn read_index_bytes(file: File) -> Result<Vec<u8>, String> {
    let too_large = "artwork index exceeds 64 MiB";
    if file.metadata().map_err(|e| e.to_string())?.len() > MAX_ARTWORK_INDEX_BYTES {
        return Err(too_large.into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_ARTWORK_INDEX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_ARTWORK_INDEX_BYTES {
        return Err(too_large.into());
    }
    Ok(bytes)
}

pub(crate) fn generation_index(root: &Path) -> Result<Value, String> {
    let index = contained_file(root, INDEX_FILE).ok_or("立绘索引不可读")?;
    let bytes = read_index_bytes(index.file)?;
    if path_token(&index.requested).as_ref() != Some(&index.token) {
        return Err("校验期间立绘索引发生变化，请重试".into());
    }
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

/// The destination must remain unpublished until verification succeeds.
/// Read through EOF to cover the ZIP decoder's CRC and detect trailing data.
pub(crate) fn copy_verified_png(
    mut input: impl Read,
    mut output: impl Write,
    bytes: u64,
    sha256: &str,
) -> Result<(), String> {
    if bytes > MAX_ARTWORK_PNG_BYTES {
        return Err("artwork PNG exceeds 32 MiB".into());
    }
    let mut hash = super::digest::Sha256::new();
    let mut header = [0; PNG_SIGNATURE.len()];
    input.read_exact(&mut header).map_err(|e| e.to_string())?;
    if bytes < header.len() as u64 {
        return Err("member exceeds declared length".into());
    }
    if &header != PNG_SIGNATURE {
        return Err("invalid PNG signature".into());
    }
    hash.update(&header);
    output.write_all(&header).map_err(|e| e.to_string())?;
    let mut remaining = bytes - header.len() as u64;
    let mut buf = [0; 65536];
    loop {
        let n = input.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        remaining = remaining
            .checked_sub(n as u64)
            .ok_or("member exceeds declared length")?;
        hash.update(&buf[..n]);
        output.write_all(&buf[..n]).map_err(|e| e.to_string())?;
    }
    if remaining != 0 || !hash.finish().eq_ignore_ascii_case(sha256) {
        return Err("PNG size or SHA-256 mismatch".into());
    }
    Ok(())
}

fn is_reserved_metadata_path(normalized: &str) -> bool {
    normalized.eq_ignore_ascii_case(INDEX_FILE) || normalized.eq_ignore_ascii_case(IMAGES_META)
}

pub(crate) fn validate_variant_meta(variant: &VariantMeta) -> Result<(), &'static str> {
    let normalized =
        super::store::normalize_path(&variant.file).map_err(|_| "invalid artwork variant path")?;
    if is_reserved_metadata_path(&normalized) {
        return Err("artwork variant path collides with generation metadata");
    }
    if !variant.bytes.is_finite()
        || variant.bytes < PNG_SIGNATURE.len() as f64
        || variant.bytes.fract() != 0.0
    {
        return Err("invalid artwork PNG byte count");
    }
    if variant.bytes > MAX_ARTWORK_PNG_BYTES as f64 {
        return Err("artwork PNG exceeds 32 MiB");
    }
    Ok(())
}

pub(crate) fn verify_variant(
    root: &Path,
    variant: &VariantMeta,
    output: impl Write,
) -> Result<(), String> {
    validate_variant_meta(variant)?;
    let name = &variant.file;
    let image = contained_file(root, name)
        .ok_or_else(|| format!("图片文件缺失：{name}。同步可能不完整，请稍后重试。"))?;
    let len = image.file.metadata().map_err(|e| e.to_string())?.len();
    if len as f64 != variant.bytes {
        return Err("立绘大小不匹配".into());
    }
    copy_verified_png(image.file, output, len, &variant.sha256)?;
    if path_token(&image.requested).as_ref() != Some(&image.token) {
        return Err("校验期间立绘发生变化，请重试".into());
    }
    Ok(())
}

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

/// Keep the pointer resolvable for inspection and cleanup, but never use an
/// oversized index as evidence that a sync can be skipped or built incrementally.
pub(crate) fn active_generation_for_sync(image_dir: &Path) -> Option<PathBuf> {
    let generation = active_generation(image_dir)?;
    let size = generation.join(INDEX_FILE).metadata().ok()?.len();
    (size <= MAX_ARTWORK_INDEX_BYTES).then_some(generation)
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
