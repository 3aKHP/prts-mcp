//! Snapshot-local mounting and routing for gamemode data.

mod integrated_strategies;
mod search;
mod stronghold_protocol;
mod tree;

use std::fmt::Write;
use std::sync::Arc;

use serde::{de::DeserializeOwned, Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::domain::view::DataView;
use crate::storage::{JsonStore, StoreError};

pub(crate) use search::mode_search_warning_summary;
pub use search::{build_mode_search, render_mode_search};

pub trait ModeProvider: Send + Sync {
    fn mount_id(&self) -> &'static str;
    fn display_name(&self) -> &'static str;
    fn load(&self, view: &DataView) -> Result<Option<Arc<dyn MountedMode>>, String>;
}

pub trait MountedMode: Send + Sync {
    fn mount_summary(&self) -> ModeNodeSummary;
    fn list_dir(&self, segments: &[&str]) -> Result<DirLookup, String>;
    fn get_entry(&self, view: &DataView, segments: &[&str]) -> Result<EntryLookup, String>;
    fn search_records(&self) -> &[ModeSearchRecord];

    /// Return search records visible under `segments` (relative to this mount).
    /// Providers with alternate views override this so default searches stay
    /// deduplicated while explicit prefixes search the requested view.
    fn search_records_for(&self, _segments: &[&str]) -> &[ModeSearchRecord] {
        self.search_records()
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModeNodeType {
    Dir,
    Entry,
}

#[derive(Clone, Serialize)]
pub struct ModeNodeSummary {
    pub path: String,
    #[serde(rename = "type")]
    pub kind: ModeNodeType,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
}

pub enum DirLookup {
    Found(Vec<ModeNodeSummary>),
    NotFound,
    IsEntry(String),
}

pub enum EntryLookup {
    Found(ModeEntryDetail),
    NotFound,
    IsDir(String),
}

#[derive(Serialize)]
pub struct ModeEntryDetail {
    #[serde(flatten)]
    pub summary: ModeNodeSummary,
    #[serde(flatten)]
    pub fields: Value,
    pub links: Vec<ModeLink>,
    #[serde(skip)]
    pub body: String,
}

pub struct ModeSearchRecord {
    pub path: String,
    pub name: String,
    pub topic: String,
    pub category: &'static str,
    pub text: String,
    pub search_text: String,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkTier {
    Direct,
    Catalog,
    Hint,
}

#[derive(Serialize)]
pub struct ModeLink {
    pub relation: &'static str,
    pub tier: LinkTier,
    pub target_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<ModeLinkTarget>,
}

#[derive(Serialize)]
pub struct ModeLinkTarget {
    pub tool: &'static str,
    pub args: Value,
}

impl ModeLink {
    /// Keep the upstream relation even when this snapshot lacks its target.
    fn direct(
        relation: &'static str,
        target_id: &str,
        label: Option<&str>,
        target: Option<ModeLinkTarget>,
    ) -> Self {
        Self {
            relation,
            tier: LinkTier::Direct,
            target_id: target_id.to_owned(),
            label: label.map(str::to_owned),
            target,
        }
    }
}

#[derive(Serialize)]
pub struct ModeListing {
    pub path: String,
    pub total: usize,
    pub offset: u64,
    pub limit: usize,
    pub has_more: bool,
    pub items: Vec<ModeNodeSummary>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<MountError>,
}

#[derive(Serialize)]
pub struct MountError {
    pub path: String,
    pub message: String,
}

impl ModeListing {
    /// Keep mount warnings visible when the output channel summarizes the listing.
    pub fn warning_summary(&self) -> Option<String> {
        if self.errors.is_empty() {
            return None;
        }
        let mut summary = format!("（结构化结果共 {} 条，详见 structuredContent）", self.total);
        append_mount_warnings(&mut summary, &self.errors);
        Some(summary)
    }
}

const PROVIDERS: &[&dyn ModeProvider] = &[
    &integrated_strategies::IntegratedStrategies,
    &stronghold_protocol::StrongholdProtocol,
];

/// Validate the VFS syntax without folding separators or relative segments.
pub fn normalize_path(raw: Option<&str>) -> Result<Vec<String>, String> {
    let raw = raw.unwrap_or_default();
    if raw == "/" || raw.is_empty() {
        return Ok(Vec::new());
    }
    let path = raw.strip_prefix('/').unwrap_or(raw);
    let path = path.strip_suffix('/').unwrap_or(path);
    path.split('/')
        .map(|segment| {
            if valid_segment(segment) {
                Ok(segment.to_owned())
            } else {
                Err("玩法路径无效。路径段不能为空，也不能包含 . 或 .. 路径段、反斜杠或 ASCII 控制字符。".into())
            }
        })
        .collect()
}

fn valid_segment(segment: &str) -> bool {
    !matches!(segment, "" | "." | "..")
        && !segment.contains(['/', '\\'])
        && !segment.bytes().any(|byte| byte.is_ascii_control())
}

/// Upstream can represent an empty optional collection as null.
fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Option::<T>::deserialize(deserializer).map(Option::unwrap_or_default)
}

fn load_mount(
    view: &DataView,
    provider: &dyn ModeProvider,
) -> Result<Option<Arc<dyn MountedMode>>, String> {
    let mount_id = provider.mount_id();
    let mounted = view.datasets.get_or_load_counted(
        &format!("modes:{mount_id}"),
        || {
            let mount = provider.load(view)?;
            // Reject cancelled mode mounts before cache publication so an
            // optional inner lookup (e.g. operator name lookup downgraded via
            // `.ok()`) can never publish an incomplete projection.
            crate::text::cancellation::check()?;
            Ok(mount)
        },
        |mount| {
            mount
                .as_ref()
                .map_or(0, |mode| mode.search_records().len() as u64)
        },
    )?;
    Ok(mounted.as_ref().clone())
}

fn find_mount(view: &DataView, id: &str) -> Result<Option<Arc<dyn MountedMode>>, String> {
    match PROVIDERS.iter().find(|provider| provider.mount_id() == id) {
        Some(provider) => load_mount(view, *provider),
        None => Ok(None),
    }
}

fn visit_mounts(view: &DataView, mut visit: impl FnMut(Arc<dyn MountedMode>)) -> Vec<MountError> {
    let mut errors = Vec::new();
    for provider in PROVIDERS {
        match load_mount(view, *provider) {
            Ok(Some(mode)) => visit(mode),
            Ok(None) => {}
            Err(message) => errors.push(MountError {
                path: format!("/{}", provider.mount_id()),
                message,
            }),
        }
    }
    errors
}

/// SQLite's raw lookup reports an absent row as an I/O error, so check the
/// source index there. Read directly on disk to preserve filesystem errors.
fn read_mode_table<T: DeserializeOwned>(view: &DataView, file: &str) -> Result<Option<T>, String> {
    let Some(store) = view.excel_store() else {
        return Ok(None);
    };
    let read_error = |error| format!("读取玩法数据 {file} 失败：{error}");
    if view.database.is_some() && !store.exists(file).map_err(read_error)? {
        return Ok(None);
    }
    match store.read_json_as(file) {
        Ok(table) => Ok(Some(table)),
        Err(StoreError::NotFound(_)) => Ok(None),
        Err(error) => Err(read_error(error)),
    }
}

pub fn list_modes(
    view: &DataView,
    path: Option<&str>,
    limit: usize,
    offset: u64,
) -> Result<ModeListing, String> {
    let segments = normalize_path(path)?;
    let path = format!("/{}", segments.join("/"));
    let mut items = Vec::new();
    let errors = if let Some((mount, rest)) = segments.split_first() {
        let mode = find_mount(view, mount)?.ok_or_else(|| missing_path(&path))?;
        let rest: Vec<_> = rest.iter().map(String::as_str).collect();
        items = match mode.list_dir(&rest)? {
            DirLookup::Found(items) => items,
            DirLookup::NotFound => return Err(missing_path(&path)),
            DirLookup::IsEntry(path) => {
                return Err(format!("`{path}` 是玩法条目，请使用 get_mode_entry。"));
            }
        };
        Vec::new()
    } else {
        visit_mounts(view, |mode| items.push(mode.mount_summary()))
    };
    let total = items.len();
    let start = usize::try_from(offset).unwrap_or(usize::MAX).min(total);
    let end = start.saturating_add(limit).min(total);
    Ok(ModeListing {
        path,
        total,
        offset,
        limit,
        has_more: end < total,
        items: items.into_iter().skip(start).take(limit).collect(),
        errors,
    })
}

pub fn get_mode_entry(view: &DataView, path: &str) -> Result<ModeEntryDetail, String> {
    let segments = normalize_path(Some(path))?;
    let Some((mount, rest)) = segments.split_first() else {
        return Err(dir_entry_error("/"));
    };
    let path = format!("/{}", segments.join("/"));
    let mode = find_mount(view, mount)?.ok_or_else(|| missing_path(&path))?;
    let rest: Vec<_> = rest.iter().map(String::as_str).collect();
    match mode.get_entry(view, &rest)? {
        EntryLookup::Found(detail) => Ok(detail),
        EntryLookup::NotFound => Err(missing_path(&path)),
        EntryLookup::IsDir(path) => Err(dir_entry_error(&path)),
    }
}

fn missing_path(path: &str) -> String {
    format!("未找到玩法路径 `{path}`。")
}

fn dir_entry_error(path: &str) -> String {
    format!("`{path}` 是玩法目录，请使用 list_modes。")
}

pub fn render_mode_listing(data: &ModeListing) -> String {
    let mut markdown = format!("# 玩法目录 `{}`（共 {} 项）", data.path, data.total);
    if data.items.is_empty() {
        markdown.push_str("\n\n当前页没有条目。");
    } else {
        markdown.push('\n');
    }
    for item in &data.items {
        let _ = write!(markdown, "\n- {} · `{}`", item.name, item.path);
        if let Some(count) = item.count {
            let _ = write!(markdown, "（{count} 项）");
        }
        if let Some(subtitle) = &item.subtitle {
            let _ = write!(markdown, " · {subtitle}");
        }
    }
    if data.has_more {
        let next = data.offset + data.items.len() as u64;
        let _ = write!(markdown, "\n\n可用 `offset={next}` 查看下一页。");
    }
    append_mount_warnings(&mut markdown, &data.errors);
    markdown
}

pub fn render_mode_entry(data: &ModeEntryDetail) -> String {
    let mut markdown = format!("# {}\n\n`{}`", data.summary.name, data.summary.path);
    if let Some(subtitle) = &data.summary.subtitle {
        let _ = write!(markdown, " · {subtitle}");
    }
    let _ = write!(markdown, "\n\n{}", data.body);
    if !data.links.is_empty() {
        markdown.push_str("\n\n## 关联");
    }
    for link in &data.links {
        let label = link.label.as_deref().unwrap_or(link.relation);
        let _ = write!(markdown, "\n- {label} · `{}`", link.target_id);
        if let Some(target) = &link.target {
            let _ = write!(markdown, " · `{}({})`", target.tool, target.args);
        }
    }
    markdown
}

fn append_mount_warnings(markdown: &mut String, errors: &[MountError]) {
    for error in errors {
        append_mount_warning(markdown, &error.path, &error.message);
    }
}

fn append_mount_warning(markdown: &mut String, path: &str, message: &str) {
    let _ = write!(markdown, "\n\n> 警告 `{path}`：{message}");
}

#[cfg(test)]
mod tests {
    use super::normalize_path;

    #[test]
    fn normalizes_root_and_optional_slashes() {
        for root in [None, Some(""), Some("/")] {
            assert_eq!(normalize_path(root).unwrap(), Vec::<String>::new());
        }
        for path in ["mode/topic", "/mode/topic", "mode/topic/", "/mode/topic/"] {
            assert_eq!(normalize_path(Some(path)).unwrap(), ["mode", "topic"]);
        }
    }

    #[test]
    fn rejects_ambiguous_and_control_segments() {
        for path in [
            "//",
            "//mode",
            "mode//",
            "mode//id",
            "mode/..",
            "./mode",
            "mode\\id",
            "mode/\0",
            "mode/\x7f",
        ] {
            assert!(normalize_path(Some(path)).is_err(), "{path:?}");
        }
    }
}
