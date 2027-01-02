//! Read-only ownership checks shared by data readers and sync.
use crate::config::DataSource;
use serde_json::json;
use std::{fs, path::Path};

pub(crate) const MARKER: &str = ".prts-data-source.json";

pub(crate) fn check_marker(root: &Path, source: &DataSource) -> Result<bool, String> {
    let path = root.join(MARKER);
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.to_string()),
        Ok(meta) if !meta.is_file() => return Err("source marker is not a regular file".into()),
        Ok(_) => (),
    }
    let value: serde_json::Value =
        serde_json::from_slice(&fs::read(path).map_err(|e| e.to_string())?)
            .map_err(|e| format!("invalid source marker: {e}"))?;
    if value != json!({"schemaVersion": 1, "repo": source.slug()}) {
        return Err(
            "data directory belongs to another source or has an invalid source marker".into(),
        );
    }
    Ok(true)
}

/// Read-only check: readers must never claim or initialize a directory.
/// A marker is written before any custom-source data, and never replaced.
pub fn verify(root: &Path, source: &DataSource) -> Result<(), String> {
    match check_marker(root, source) {
        Ok(true) => Ok(()),
        Ok(false) if source.is_default() => Ok(()),
        Ok(false) => Err(format!(
            "{}: custom data source marker missing",
            root.display()
        )),
        Err(error) => Err(format!("{}: {error}", root.display())),
    }
}
