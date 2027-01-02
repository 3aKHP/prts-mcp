//! Offline observations never initialize a server or adopt a data directory.
use crate::{
    config::{DataBackend, RuntimeConfig},
    storage::{database, generation::extract_meta_path, identity::path_token},
    sync::source_guard,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub fn check(name: &str, state: &str, message: &str, path: Option<&Path>) -> Value {
    json!({"name":name,"status":state,"message":message,"path":super::report::path_value(path)})
}
pub fn successful(checks: &[Value]) -> bool {
    checks.iter().all(|v| v["status"] != "error")
}
fn pointers(cfg: &RuntimeConfig) -> Vec<PathBuf> {
    let mut paths = vec![
        cfg.database_dir.join(database::ACTIVE),
        cfg.database_dir.join(database::PREVIOUS),
        crate::storage::gamedata_pair_path_for_read(&cfg.gamedata_path, &cfg.levels_path),
        extract_meta_path(&cfg.gamedata_path),
        extract_meta_path(&cfg.levels_path),
        crate::storage::images::meta_path(&cfg.images_path),
        cfg.storyjson_zip.clone(),
    ];
    paths.extend(
        source_guard::sync_roots(cfg)
            .iter()
            .map(|p| p.join(crate::storage::source_guard::MARKER)),
    );
    if let Some(bundle) = &cfg.bundle_root {
        let b = crate::config::BundleRoots::of(bundle);
        paths.extend([
            crate::storage::gamedata_pair_path_for_read(&b.gamedata, &b.levels),
            extract_meta_path(&b.gamedata),
            extract_meta_path(&b.levels),
            b.excel_zip,
            b.levels_zip,
            b.storyjson_zip,
        ]);
    }
    paths
}
fn generations(cfg: &RuntimeConfig) -> Vec<Value> {
    [database::ACTIVE, database::PREVIOUS].iter().map(|name| {
        let path=cfg.database_dir.join(name);
        match std::fs::read_to_string(&path){
            Ok(text)=>match database::ActiveDatabase::parse(&text){
                Ok(p)=>json!({"name":name,"status":"present","path":super::report::path_value(Some(&p.path(&cfg.database_dir))),"source_version":p.source_version,"revision":p.revision,"sha256":p.sha256}),
                Err(_)=>json!({"name":name,"status":"invalid","path":super::report::path_value(Some(&path))}),
            },
            Err(e)=>json!({"name":name,"status":if e.kind()==std::io::ErrorKind::NotFound{"missing"}else{"unreadable"},"path":super::report::path_value(Some(&path))}),
        }
    }).collect()
}

pub fn data(cfg: &RuntimeConfig, full: bool) -> (Value, i32) {
    let watched = pointers(cfg);
    let before: Vec<_> = watched.iter().map(|p| path_token(p)).collect();
    let mut checks = Vec::new();
    check_sources(cfg, full, &mut checks);
    let generations = generations(cfg);
    let (database_reports, database_available) =
        inspect_databases(cfg, full, &generations, &mut checks);
    // Reuse only the JSON path resolver, never SQLite admission (which may write a stamp).
    let json_allowed = cfg.data_backend == DataBackend::Json || cfg.allow_json_fallback;
    let view = crate::app::json::resolve_view(cfg);
    let json_paths = json!({"excel":super::report::path_value(view.excel_root.as_deref()),"levels":super::report::path_value(view.levels_root.as_deref()),"story":super::report::path_value(view.story_zip.as_deref())});
    let json_available = json_allowed
        && (view.excel_root.is_some() || view.levels_root.is_some() || view.story_zip.is_some());
    if full && json_allowed && !database_available {
        verify_json(&view, &mut checks);
    }
    let backend = if database_available {
        "sqlite"
    } else if json_available {
        "json"
    } else {
        "unavailable"
    };
    if backend == "unavailable" {
        checks.push(check(
            "data_availability",
            if full { "error" } else { "warning" },
            "无可用本地游戏数据；首次使用可能需要同步",
            None,
        ));
    }
    let image_root = inspect_images(cfg, full, &mut checks);
    let after: Vec<_> = watched.iter().map(|p| path_token(p)).collect();
    if before != after {
        checks.push(check(
            "snapshot",
            "error",
            "检查期间激活代次发生变化，请重试",
            None,
        ));
    }
    let ok = successful(&checks);
    (
        json!({"schema_version":1,"scope":"local","ok":ok,"verification":if full{"full"}else{"metadata_only"},"source":cfg.data_source.slug(),"preferred_backend":super::report::backend(cfg),"available_backend":backend,"allow_json_fallback":cfg.allow_json_fallback,"database_generations":generations,"database_candidates":database_reports,"json_paths":json_paths,"images_generation":super::report::path_value(image_root.as_deref()),"checks":checks}),
        if ok { 0 } else { 1 },
    )
}

fn check_sources(cfg: &RuntimeConfig, full: bool, checks: &mut Vec<Value>) {
    for root in source_guard::sync_roots(cfg) {
        if root.exists() {
            let result = source_guard::verify(&root, &cfg.data_source);
            let empty = std::fs::read_dir(&root)
                .ok()
                .is_some_and(|mut it| it.next().is_none());
            checks.push(check(
                "source_ownership",
                if result.is_ok() {
                    "ok"
                } else if empty && !full {
                    "warning"
                } else {
                    "error"
                },
                if result.is_ok() {
                    "数据源归属匹配"
                } else if empty {
                    "空目录尚未绑定数据源"
                } else {
                    "数据源标记缺失、损坏或不匹配"
                },
                Some(&root),
            ));
        }
    }
}

fn inspect_databases(
    cfg: &RuntimeConfig,
    full: bool,
    generations: &[Value],
    checks: &mut Vec<Value>,
) -> (Vec<Value>, bool) {
    if cfg.data_backend == DataBackend::Sqlite && cfg.custom_database.is_none() {
        for p in generations {
            if p["status"] == "invalid" || p["status"] == "unreadable" {
                checks.push(check(
                    "database_pointer",
                    "error",
                    "数据库代次指针无效或不可读",
                    Some(&cfg.database_dir),
                ));
            }
        }
    }
    let candidates = database::candidates(
        cfg.custom_database.as_deref(),
        &cfg.database_dir,
        cfg.bundle_root.as_deref(),
    );
    let mut database_reports = Vec::new();
    let mut database_available = false;
    if cfg.data_backend == DataBackend::Sqlite {
        for candidate in candidates {
            if !candidate.path.exists() {
                database_reports
                    .push(json!({"path":super::report::path_value(Some(&candidate.path)),"status":"missing","verified":false}));
                continue;
            }
            let result = if full {
                crate::storage::inspection::database(&candidate)
            } else {
                crate::storage::sqlite::GameDb::for_inspection(&candidate.path).and_then(|db| {
                    if db.derived_ready() {
                        Ok(db)
                    } else {
                        Err("派生查询数据未就绪".into())
                    }
                })
            };
            let result = result.and_then(|db| {
                if cfg.custom_database.is_some() {
                    return Ok(true);
                }
                // Match server admission: a managed, structurally valid empty
                // database does not suppress the JSON fallback.
                let view = crate::app::DataView::from_database(
                    db,
                    cfg.excel_path.clone(),
                    cfg.levels_path.clone(),
                )?;
                Ok(view.excel_root.is_some()
                    || view.levels_root.is_some()
                    || view.story_zip.is_some())
            });
            let ok = result.is_ok();
            let usable = result.as_ref().is_ok_and(|usable| *usable);
            database_available |= usable;
            if let Err(error) = &result {
                checks.push(check("database", "error", error, Some(&candidate.path)));
            }
            database_reports.push(json!({"path":super::report::path_value(Some(&candidate.path)),"status":if ok{if full{"verified"}else{"present_unverified"}}else{"invalid"},"verified":ok&&full,"usable":usable}));
        }
    }
    (database_reports, database_available)
}

fn verify_json(view: &crate::app::DataView, checks: &mut Vec<Value>) {
    let excel = crate::sync::datasets::gamedata_excel();
    let levels = crate::sync::datasets::gamedata_levels();
    for (name, root, is_zip, tree_required, archive_required) in [
        (
            "excel",
            view.excel_root.as_deref(),
            view.excel_zip.is_some(),
            excel
                .required_files
                .iter()
                .map(|p| {
                    p.strip_prefix("zh_CN/gamedata/excel/")
                        .unwrap_or(p)
                        .to_owned()
                })
                .collect::<Vec<_>>(),
            excel.required_files,
        ),
        (
            "levels",
            view.levels_root.as_deref(),
            view.levels_zip.is_some(),
            levels.required_files.clone(),
            levels.required_files,
        ),
    ] {
        let result = root.ok_or_else(|| "数据不可用".to_string()).and_then(|p| {
            if is_zip || p.is_file() {
                crate::storage::inspection::json_archive(p, &archive_required)
            } else {
                crate::storage::inspection::json_tree(p, &tree_required)
            }
        });
        checks.push(check(
            name,
            if result.is_ok() { "ok" } else { "error" },
            &result
                .map(|n| format!("已检查 {n} 个 JSON 文件"))
                .unwrap_or_else(|e| e),
            root,
        ));
    }
    let result = view
        .story_zip
        .as_deref()
        .ok_or_else(|| "剧情数据不可用".to_string())
        .and_then(crate::storage::inspection::story);
    checks.push(check(
        "story",
        if result.is_ok() { "ok" } else { "error" },
        &result
            .map(|n| format!("已检查 {n} 个剧情 JSON 条目"))
            .unwrap_or_else(|e| e),
        view.story_zip.as_deref(),
    ));
}

fn inspect_images(cfg: &RuntimeConfig, full: bool, checks: &mut Vec<Value>) -> Option<PathBuf> {
    let image_root = if cfg.images_enabled && cfg.local_image {
        crate::sync::images_meta::active_generation(&cfg.images_path)
    } else {
        None
    };
    if full && cfg.images_enabled && cfg.local_image {
        let result = crate::storage::inspection::artwork(&cfg.images_path, cfg.original_image);
        checks.push(check(
            "images",
            if result.is_ok() { "ok" } else { "error" },
            &result
                .map(|n| format!("已检查 {n} 个立绘文件"))
                .unwrap_or_else(|e| e),
            Some(&cfg.images_path),
        ));
    }
    image_root
}

fn format_bytes(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * MIB;
    if bytes as f64 >= GIB {
        format!("{:.2} GiB", bytes as f64 / GIB)
    } else {
        format!("{:.1} MiB", bytes as f64 / MIB)
    }
}

fn recommended_disk_bytes(cfg: &RuntimeConfig, root: &Path) -> u64 {
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;
    let mut bytes = 0u64;
    if cfg.data_backend == DataBackend::Sqlite
        && cfg.custom_database.is_none()
        && root == cfg.database_dir
    {
        // SQLite active + previous generations plus download/decompression peak (~1.1 GiB).
        bytes = bytes.saturating_add(1126 * MIB);
    } else if cfg.data_backend == DataBackend::Json
        && ((!cfg.is_custom_gamedata && (root == cfg.gamedata_path || root == cfg.levels_path))
            || (cfg.story_sync_enabled
                && cfg.storyjson_zip.parent().unwrap_or(Path::new(".")) == root))
    {
        bytes = bytes.saturating_add(512 * MIB);
    }
    if cfg.images_enabled && cfg.local_image && root == cfg.images_path {
        bytes = bytes.saturating_add(if cfg.original_image { 6 * GIB } else { 3 * GIB });
    }
    bytes.max(512 * MIB)
}

fn evaluate_disk_space(
    root: &Path,
    probe_path: Option<&Path>,
    available_bytes: Option<u64>,
    recommended_bytes: u64,
) -> (Value, Value) {
    let (status, message) = match available_bytes {
        Some(avail) if avail >= recommended_bytes => (
            "ok",
            format!(
                "可用磁盘空间 {}，满足建议余量 {}",
                format_bytes(avail),
                format_bytes(recommended_bytes)
            ),
        ),
        Some(avail) => (
            "warning",
            format!(
                "可用磁盘空间 {} 低于同步更新建议余量 {}；更新暂存或换代可能失败",
                format_bytes(avail),
                format_bytes(recommended_bytes)
            ),
        ),
        None => ("unknown", "无法查询目标文件系统的可用磁盘空间".to_owned()),
    };
    let entry = json!({
        "path": super::report::path_value(Some(root)),
        "probe_path": super::report::path_value(probe_path),
        "available_bytes": available_bytes,
        "recommended_bytes": recommended_bytes,
        "status": status,
    });
    (entry, check("disk_space", status, &message, Some(root)))
}

pub fn local_doctor(cfg: &RuntimeConfig) -> Value {
    let (data, _) = data(cfg, false);
    let mut checks = data["checks"].as_array().cloned().unwrap_or_default();
    let mut disk_space = Vec::new();
    checks.push(check(
        "configuration",
        "ok",
        "配置已解析；当前检查不代表运行中实例",
        None,
    ));
    let release_signature = super::report::signature_summary(cfg);
    checks.push(release_signature_check(cfg));
    for root in source_guard::sync_roots(cfg) {
        if let Some(entry) = inspect_sync_directory(cfg, &root, &mut checks) {
            disk_space.push(entry);
        }
    }
    check_custom_paths(cfg, &data, &mut checks);
    json!({"schema_version":1,"scope":"local","ok":successful(&checks),"release_signature":release_signature,"checks":checks,"disk_space":disk_space,"data":data})
}

fn release_signature_check(cfg: &RuntimeConfig) -> Value {
    use crate::sync::signature::{KeyStatus, SignaturePolicy};
    let message = match &cfg.signature_policy {
        SignaturePolicy::Required(keyring) if cfg.data_source.is_default() => {
            let active = keyring
                .keys()
                .iter()
                .filter(|k| k.status == KeyStatus::Active)
                .count();
            format!("默认源已强制启用发布签名校验（内置官方钥匙串，{active} 把活跃公钥）")
        }
        SignaturePolicy::Required(keyring) => {
            let key_id = keyring
                .keys()
                .first()
                .map(|k| k.key_id.as_str())
                .unwrap_or("unknown");
            format!("自定义源已启用强制发布签名校验（PRTS_DATA_SOURCE_PUBKEY keyId={key_id}）")
        }
        SignaturePolicy::DisabledCustomSource => {
            "自定义源未配置 PRTS_DATA_SOURCE_PUBKEY；发布签名未启用，仅执行 TLS 与 SHA-256 校验"
                .into()
        }
    };
    check("release_signature", "ok", &message, None)
}

fn inspect_sync_directory(
    cfg: &RuntimeConfig,
    root: &Path,
    checks: &mut Vec<Value>,
) -> Option<Value> {
    let ancestor = root.ancestors().find(|p| p.exists());
    let Some(meta) = ancestor.and_then(|p| std::fs::metadata(p).ok()) else {
        checks.push(check(
            "sync_directory",
            "error",
            "无法读取同步目录或其祖先",
            Some(root),
        ));
        return None;
    };
    if !meta.is_dir() {
        checks.push(check(
            "sync_directory",
            "error",
            "同步路径或祖先不是目录",
            Some(root),
        ));
        return None;
    }
    let (status, message) = if cfg!(unix) && meta.permissions().readonly() {
        ("error", "目录权限位不允许写入")
    } else {
        ("unknown", "未执行写入探测；实际可写性由运行身份与 ACL 决定")
    };
    checks.push(check("sync_permissions", status, message, Some(root)));
    let available = ancestor.and_then(crate::diagnostics::available_disk_bytes);
    let (entry, disk_check) =
        evaluate_disk_space(root, ancestor, available, recommended_disk_bytes(cfg, root));
    checks.push(disk_check);
    Some(entry)
}

fn check_custom_paths(cfg: &RuntimeConfig, data: &Value, checks: &mut Vec<Value>) {
    if let Some(path) = &cfg.custom_database {
        if !path.is_file() {
            checks.push(check(
                "custom_database",
                "error",
                "显式只读数据库不存在",
                Some(path),
            ));
        }
    }
    if cfg.data_backend == DataBackend::Json {
        if cfg.is_custom_gamedata && data["json_paths"]["excel"].is_null() {
            checks.push(check(
                "custom_gamedata",
                "error",
                "显式游戏数据路径没有完整游戏表",
                Some(&cfg.gamedata_path),
            ));
        }
        if !cfg.story_sync_enabled && !cfg.storyjson_zip.is_file() {
            checks.push(check(
                "custom_story",
                "error",
                "显式剧情 ZIP 不存在",
                Some(&cfg.storyjson_zip),
            ));
        }
    }
    if let Some(path) = &cfg.network.extra_ca {
        let valid = std::fs::read(path)
            .ok()
            .and_then(|pem| reqwest::Certificate::from_pem(&pem).ok())
            .is_some();
        checks.push(check(
            "wiki_ca",
            if valid { "ok" } else { "error" },
            if valid {
                "Wiki CA 文件可读取"
            } else {
                "Wiki CA 文件不可读取或不是有效 PEM"
            },
            Some(path),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluate_disk_space_classifies_ok_warning_and_unknown() {
        let root = Path::new("/tmp/prts-db");
        let probe = Path::new("/tmp");
        let rec = 1126 * 1024 * 1024;

        let (entry_ok, check_ok) = evaluate_disk_space(root, Some(probe), Some(rec), rec);
        assert_eq!(entry_ok["status"], "ok");
        assert_eq!(entry_ok["available_bytes"], rec);
        assert_eq!(entry_ok["recommended_bytes"], rec);
        assert_eq!(check_ok["name"], "disk_space");
        assert_eq!(check_ok["status"], "ok");

        let (entry_warn, check_warn) = evaluate_disk_space(root, Some(probe), Some(rec - 1), rec);
        assert_eq!(entry_warn["status"], "warning");
        assert_eq!(check_warn["status"], "warning");
        assert!(successful(&[check_warn]));

        let (entry_unk, check_unk) = evaluate_disk_space(root, Some(probe), None, rec);
        assert_eq!(entry_unk["status"], "unknown");
        assert!(entry_unk["available_bytes"].is_null());
        assert_eq!(check_unk["status"], "unknown");
        assert!(successful(&[check_unk]));
    }

    #[test]
    fn recommended_disk_bytes_scales_with_backend_and_artwork() {
        let cfg = RuntimeConfig::try_from_lookup(|_| None).unwrap();
        assert_eq!(
            recommended_disk_bytes(&cfg, &cfg.database_dir),
            1126 * 1024 * 1024
        );

        let mut env = std::collections::HashMap::new();
        env.insert("PRTS_DATA_BACKEND", "json");
        env.insert("LOCAL_IMAGE", "true");
        let json_cfg =
            RuntimeConfig::try_from_lookup(|k| env.get(k).map(|v| (*v).to_owned())).unwrap();
        assert_eq!(
            recommended_disk_bytes(&json_cfg, &json_cfg.gamedata_path),
            512 * 1024 * 1024
        );
        assert_eq!(
            recommended_disk_bytes(&json_cfg, &json_cfg.images_path),
            3 * 1024 * 1024 * 1024
        );

        env.insert("ORIGINAL_IMAGE", "true");
        let orig_cfg =
            RuntimeConfig::try_from_lookup(|k| env.get(k).map(|v| (*v).to_owned())).unwrap();
        assert_eq!(
            recommended_disk_bytes(&orig_cfg, &orig_cfg.images_path),
            6 * 1024 * 1024 * 1024
        );
    }
}
