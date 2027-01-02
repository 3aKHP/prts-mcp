//! Local AKDP-backed artwork backend — port of TS `data/artworkLocal.ts`.

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use super::format::{
    artwork_list_item, build_artwork_label, normalized_artwork_form_name, render_list, CharSkins,
};
use crate::config::RuntimeConfig;
use crate::contracts::images::{
    parse_index, ArtworkEntry, ImagesIndex, VariantMeta, VARIANT_ORDER,
};
use crate::domain::operator;
use crate::domain::view::DataView;
use crate::storage::images::{active_generation, contained_path, generation_index, verify_variant};
use crate::storage::projection::Projection;
use crate::storage::JsonStore;

/// Forms that deliberately share the base character's display name.
pub const ARTWORK_FORM_CHAR_IDS: [(&str, &str); 2] = [
    ("阿米娅(近卫)", "char_1001_amiya2"),
    ("阿米娅(医疗)", "char_1037_amiya3"),
];

const DISPLAY_SKIN: Projection = Projection::Fields(&[
    ("skinName", Projection::All),
    ("skinGroupName", Projection::All),
    ("obtainApproach", Projection::All),
    ("description", Projection::All),
]);
const SKIN_ENTRY: Projection = Projection::Fields(&[("displaySkin", DISPLAY_SKIN)]);

pub fn resolve_artwork_char_id(
    view: &DataView,
    operator_name: &str,
) -> Result<Option<String>, String> {
    let normalized = normalized_artwork_form_name(operator_name);
    if let Some((_, id)) = ARTWORK_FORM_CHAR_IDS
        .iter()
        .find(|(name, _)| *name == normalized)
    {
        return Ok(Some(id.to_string()));
    }
    operator::resolve_char_id(view, operator_name)
}

pub fn char_id_of(skin_id: &str) -> String {
    skin_id
        .split('#')
        .next()
        .unwrap_or(skin_id)
        .split('@')
        .next()
        .unwrap_or(skin_id)
        .to_string()
}

pub fn data_not_ready_message() -> String {
    "立绘数据未就绪。可能原因：IMAGES_ENABLED 未开启，或图片同步仍在进行中。请稍后重试；若持续不可用，请检查网络或 GITHUB_TOKEN。".to_string()
}

/// skin_table.json charSkins mapping through the per-generation dataset
/// cache; empty when excel is unavailable or the file is missing.
pub fn get_char_skins(view: &DataView) -> std::sync::Arc<CharSkins> {
    let datasets = std::sync::Arc::clone(&view.datasets);
    let view = view.clone();
    let skins = datasets.get_or_load_counted(
        "images:char_skins",
        move || {
            let Some(store) = view.excel_store() else {
                return Ok(CharSkins::new());
            };
            if !store.exists("skin_table.json").unwrap_or(false) {
                return Ok(CharSkins::new());
            }
            let table = store
                .read_json_projected(
                    "skin_table.json",
                    Projection::Fields(&[("charSkins", Projection::Values(&SKIN_ENTRY))]),
                )
                .map_err(|e| format!("skin_table: {e}"))?;
            let mut out = CharSkins::new();
            if let Some(raw) = table.get("charSkins").and_then(|c| c.as_object()) {
                for (sid, entry) in raw {
                    let display = entry.get("displaySkin");
                    out.insert(
                        sid.clone(),
                        super::format::DisplaySkin {
                            skin_name: display
                                .and_then(|d| d.get("skinName"))
                                .and_then(|v| v.as_str())
                                .map(str::to_string),
                            skin_group_name: display
                                .and_then(|d| d.get("skinGroupName"))
                                .and_then(|v| v.as_str())
                                .map(str::to_string),
                            obtain_approach: display
                                .and_then(|d| d.get("obtainApproach"))
                                .and_then(|v| v.as_str())
                                .map(str::to_string),
                            description: display
                                .and_then(|d| d.get("description"))
                                .and_then(|v| v.as_str())
                                .map(str::to_string),
                        },
                    );
                }
            }
            Ok(out)
        },
        |skins| skins.len() as u64,
    );
    skins.unwrap_or_else(|_: String| std::sync::Arc::new(CharSkins::new()))
}

/// Resolve one generation per call. A legacy unmarked directory may become
/// bound to a custom source between the initial check and pointer resolution.
fn verified_generation(config: &RuntimeConfig) -> Result<Option<PathBuf>, String> {
    let root = &config.images_path;
    let verify = || {
        crate::storage::source_guard::verify(root, &config.data_source).map_err(|error| {
            crate::log_warn(&error);
            "本地立绘数据源与配置不一致，请使用独立数据目录。".to_string()
        })
    };
    verify()?;
    let Some(generation) = active_generation(root) else {
        return Ok(None);
    };
    if config.data_source.is_default() {
        verify()?;
    }
    Ok(contained_path(root, &generation))
}

fn load_index(gen_dir: &Path) -> Result<ImagesIndex, String> {
    match generation_index(gen_dir) {
        Ok(value) => parse_index(&value).ok_or_else(data_not_ready_message),
        Err(error) if error.contains("exceeds 64 MiB") => Err(
            "本地立绘索引超过本地固定上限（64 MiB），无法读取。请检查自定义数据源或切换合规立绘源后重新同步（prtsctl data sync --target images）。"
                .to_owned(),
        ),
        Err(_) => Err(data_not_ready_message()),
    }
}

fn available_variants(entry: &ArtworkEntry) -> Vec<&str> {
    let mut out = Vec::new();
    for v in VARIANT_ORDER {
        if entry.variants.contains_key(v) {
            out.push(v);
        }
    }
    out
}

pub enum ArtworkOutcome {
    /// Rendered markdown + structured payload + summary (list or get).
    Structured {
        data: Value,
        markdown: String,
        summary: Option<String>,
    },
    /// Get outcome with image bytes.
    Image {
        data: Value,
        markdown: String,
        summary: String,
        image_b64: String,
        mime: String,
    },
    /// Cancelled cooperatively before completion.
    Cancelled(String),
    /// String message (text-only result).
    Message(String),
}

pub fn list_artworks_local(
    view: &DataView,
    operator_name: &str,
    config: &RuntimeConfig,
) -> ArtworkOutcome {
    let gen_dir = match verified_generation(config) {
        Ok(dir) => dir,
        Err(message) => return ArtworkOutcome::Message(message),
    };
    let char_id = match resolve_artwork_char_id(view, operator_name) {
        Ok(id) => id,
        Err(_) => return ArtworkOutcome::Message(data_not_ready_message()),
    };
    let Some(char_id) = char_id else {
        return ArtworkOutcome::Message(format!(
            "找不到干员「{operator_name}」。建议先用 search_prts 确认准确的中文名称。"
        ));
    };
    let Some(gen_dir) = gen_dir.as_deref() else {
        return ArtworkOutcome::Message(data_not_ready_message());
    };
    if let Err(error) = crate::text::cancellation::check() {
        return ArtworkOutcome::Cancelled(error);
    }
    let index = match load_index(gen_dir) {
        Ok(index) => index,
        Err(message) => return ArtworkOutcome::Message(message),
    };
    if let Err(error) = crate::text::cancellation::check() {
        return ArtworkOutcome::Cancelled(error);
    }

    let mut matched: Vec<(&String, &ArtworkEntry)> = index
        .artworks
        .iter()
        .filter(|(sid, _)| char_id_of(sid) == char_id)
        .collect();
    matched.sort_by(|a, b| crate::text::js_compat::compare_ids(a.0, b.0));
    if matched.is_empty() {
        return ArtworkOutcome::Message(format!("未找到「{operator_name}」的立绘数据。"));
    }

    let char_skins = get_char_skins(view);
    let artworks: Vec<Value> = matched
        .iter()
        .map(|(sid, entry)| {
            let mut variants = Map::new();
            for v in available_variants(entry) {
                let vm = &entry.variants[v];
                variants.insert(
                    v.to_string(),
                    json!({
                        "width": crate::text::numbers::json_number_value(vm.width),
                        "height": crate::text::numbers::json_number_value(vm.height),
                        "bytes": crate::text::numbers::json_number_value(vm.bytes),
                    }),
                );
            }
            let display = char_skins.get(*sid);
            artwork_list_item(
                sid,
                &build_artwork_label(sid, &char_skins),
                &entry.kind,
                variants,
                display.and_then(|d| d.skin_group_name.clone()),
                display.and_then(|d| d.obtain_approach.clone()),
                display.and_then(|d| d.description.clone()),
            )
        })
        .collect();

    let markdown = render_list(operator_name, &artworks);
    let total = artworks.len();
    let data = json!({
        "operator_name": operator_name,
        "char_id": char_id,
        "total": total,
        "artworks": artworks,
    });
    ArtworkOutcome::Structured {
        data,
        markdown,
        summary: Some(format!(
            "「{operator_name}」共 {total} 张立绘，详见 structuredContent"
        )),
    }
}

/// Bound the read even if the file grows, then authenticate the same
/// bytes that will be encoded into the response.
fn read_contained_png(gen_dir: &Path, variant: &VariantMeta) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    verify_variant(gen_dir, variant, &mut bytes)?;
    Ok(bytes)
}

pub fn get_artwork_local(
    view: &DataView,
    operator_name: &str,
    artwork_id: &str,
    variant: Option<&str>,
    config: &RuntimeConfig,
) -> ArtworkOutcome {
    let gen_dir = match verified_generation(config) {
        Ok(dir) => dir,
        Err(message) => return ArtworkOutcome::Message(message),
    };
    let chosen = variant.unwrap_or("large");
    let Some(gen_dir) = gen_dir.as_deref() else {
        return ArtworkOutcome::Message(data_not_ready_message());
    };
    if let Err(error) = crate::text::cancellation::check() {
        return ArtworkOutcome::Cancelled(error);
    }
    let index = match load_index(gen_dir) {
        Ok(index) => index,
        Err(message) => return ArtworkOutcome::Message(message),
    };
    if let Err(error) = crate::text::cancellation::check() {
        return ArtworkOutcome::Cancelled(error);
    }

    let Some(entry) = index.artworks.get(artwork_id) else {
        return ArtworkOutcome::Message(format!(
            "找不到 artwork_id「{artwork_id}」。该 ID 不透明，请用 action=list 重新获取。"
        ));
    };
    let char_id = match resolve_artwork_char_id(view, operator_name) {
        Ok(id) => id,
        Err(_) => return ArtworkOutcome::Message(data_not_ready_message()),
    };
    let Some(char_id) = char_id else {
        return ArtworkOutcome::Message(format!(
            "找不到干员「{operator_name}」。建议先用 search_prts 确认准确的中文名称。"
        ));
    };
    if char_id_of(artwork_id) != char_id {
        return ArtworkOutcome::Message(format!(
            "该 artwork_id 不属于干员「{operator_name}」。artwork_id 为不透明 token，请用 action=list 重新获取。"
        ));
    }
    let Some(variant_meta) = entry.variants.get(chosen) else {
        let available = available_variants(entry).join("、");
        let available = if available.is_empty() {
            "无"
        } else {
            &available
        };
        return ArtworkOutcome::Message(format!(
            "artwork_id「{artwork_id}」不提供「{chosen}」变体（可用：{available}）。"
        ));
    };
    if let Err(error) = crate::text::cancellation::check() {
        return ArtworkOutcome::Cancelled(error);
    }
    let image_bytes = match read_contained_png(gen_dir, variant_meta) {
        Ok(bytes) => bytes,
        Err(_) => {
            if chosen == "original"
                && variant_meta.bytes > crate::storage::images::MAX_ARTWORK_PNG_BYTES as f64
            {
                return ArtworkOutcome::Message(
                    "该原图变体声明大小超过本地固定上限（32 MiB），无法通过本地同步或读取提供。请改用 large / preview 变体。"
                        .to_owned(),
                );
            }
            if chosen == "original"
                && !config.original_image
                && contained_path(gen_dir, &gen_dir.join(&variant_meta.file)).is_none()
            {
                return ArtworkOutcome::Message(
                    "本地原图未启用（ORIGINAL_IMAGE=false），该变体未同步。请启用 ORIGINAL_IMAGE=true 并运行 prtsctl data sync --target images，或改用 large / preview 变体。"
                        .to_owned(),
                );
            }
            return ArtworkOutcome::Message(
                "本地立绘文件缺失或校验失败。请重新同步立绘数据后重试。".to_owned(),
            );
        }
    };
    if let Err(error) = crate::text::cancellation::check() {
        return ArtworkOutcome::Cancelled(error);
    }

    let image_base64 = super::base64_encode(&image_bytes);
    if let Err(error) = crate::text::cancellation::check() {
        return ArtworkOutcome::Cancelled(error);
    }
    let char_skins = get_char_skins(view);
    let label = build_artwork_label(artwork_id, &char_skins);
    let markdown = format!(
        "**{label}**（{operator_name}）\n变体：{chosen}｜尺寸：{}×{}｜{} bytes\nartwork_id：`{artwork_id}`",
        format_number(variant_meta.width),
        format_number(variant_meta.height),
        format_number(variant_meta.bytes),
    );
    let data = json!({
        "operator_name": operator_name,
        "artwork_id": artwork_id,
        "label": label,
        "variant": chosen,
        "width": crate::text::numbers::json_number_value(variant_meta.width),
        "height": crate::text::numbers::json_number_value(variant_meta.height),
        "bytes": crate::text::numbers::json_number_value(variant_meta.bytes),
        "sha256": variant_meta.sha256,
    });
    ArtworkOutcome::Image {
        data,
        markdown,
        summary: format!("{operator_name} 的「{label}」（{chosen}）"),
        image_b64: image_base64,
        mime: "image/png".to_string(),
    }
}

/// JS Number→string for width/height/bytes (integral values print bare).
fn format_number(value: f64) -> String {
    crate::text::numbers::js_number_to_string(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::images::INDEX_FILE;
    use crate::storage::images::{MAX_ARTWORK_PNG_BYTES, PNG_SIGNATURE};

    #[test]
    fn char_id_shapes() {
        assert_eq!(char_id_of("char_002_amiya#2"), "char_002_amiya");
        assert_eq!(char_id_of("char_002_amiya@skin1#1"), "char_002_amiya");
        assert_eq!(char_id_of("char_002_amiya"), "char_002_amiya");
    }

    #[test]
    fn source_mismatch_precedes_missing_generation() {
        let mut config = RuntimeConfig::from_lookup(|_| None);
        config.images_path = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        config.data_source = crate::config::DataSource::parse(Some("team/assets")).unwrap();
        assert_eq!(
            verified_generation(&config).unwrap_err(),
            "本地立绘数据源与配置不一致，请使用独立数据目录。"
        );
        assert!(!config.images_path.exists());
    }

    fn variant(name: &str, bytes: &[u8]) -> VariantMeta {
        VariantMeta {
            file: name.into(),
            width: 1.0,
            height: 1.0,
            bytes: bytes.len() as f64,
            sha256: crate::storage::digest::hash_bytes(bytes),
        }
    }

    #[test]
    fn png_checks_magic_size_limit_and_same_size_corruption() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("a.png");
        let png = [PNG_SIGNATURE.as_slice(), b"test"].concat();
        std::fs::write(&path, &png).unwrap();
        let mut meta = variant("a.png", &png);
        assert_eq!(read_contained_png(&dir, &meta).unwrap(), png);
        meta.bytes += 1.0;
        assert!(read_contained_png(&dir, &meta).is_err());
        meta.bytes -= 1.0;
        std::fs::write(&path, [PNG_SIGNATURE.as_slice(), b"edit"].concat()).unwrap();
        assert!(read_contained_png(&dir, &meta).is_err());
        std::fs::write(&path, b"wrong magic").unwrap();
        assert!(read_contained_png(&dir, &variant("a.png", b"wrong magic")).is_err());
        std::fs::File::create(&path)
            .unwrap()
            .set_len(MAX_ARTWORK_PNG_BYTES + 1)
            .unwrap();
        meta.bytes = (MAX_ARTWORK_PNG_BYTES + 1) as f64;
        assert!(read_contained_png(&dir, &meta).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corrupt_local_png_returns_chinese_recovery_message() {
        let mut config = RuntimeConfig::from_lookup(|_| None);
        config.images_path = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let generation = config.images_path.join("active");
        std::fs::create_dir_all(&generation).unwrap();
        std::fs::write(
            config.images_path.join(".images_meta.json"),
            r#"{"generation_root":"active"}"#,
        )
        .unwrap();
        let id = "char_1001_amiya2#1";
        let valid = [PNG_SIGNATURE.as_slice(), b"good"].concat();
        let index = json!({
            "schemaVersion":"akdp-images/v1",
            "artworks":{(id):{"large":{"file":"a.png","w":1,"h":1,"bytes":valid.len(),
                "sha256":crate::storage::digest::hash_bytes(&valid)}}}
        });
        std::fs::write(generation.join(INDEX_FILE), index.to_string()).unwrap();
        for bytes in [
            b"wrong header".to_vec(),
            [PNG_SIGNATURE.as_slice(), b"edit"].concat(),
            valid[..4].to_vec(),
        ] {
            std::fs::write(generation.join("a.png"), bytes).unwrap();
            let ArtworkOutcome::Message(message) =
                get_artwork_local(&DataView::unavailable(), "阿米娅(近卫)", id, None, &config)
            else {
                panic!("corrupt local image must return a message");
            };
            assert_eq!(
                message,
                "本地立绘文件缺失或校验失败。请重新同步立绘数据后重试。"
            );
        }
        std::fs::remove_dir_all(config.images_path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn path_containment_rejects_escape() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let generation = dir.join("generation");
        std::fs::create_dir_all(&generation).unwrap();
        std::fs::write(dir.join("a.png"), PNG_SIGNATURE).unwrap();
        std::os::unix::fs::symlink(&dir, generation.join("outside")).unwrap();
        let err =
            read_contained_png(&generation, &variant("outside/a.png", PNG_SIGNATURE)).unwrap_err();
        assert!(err.starts_with("图片文件缺失"), "{err}");
        std::fs::write(dir.join(INDEX_FILE), r#"{"schemaVersion":"akdp-images/v1","baselineVersion":"a","currentVersion":"a","shards":{},"artworks":{}}"#).unwrap();
        assert!(load_index(&dir).is_ok());
        std::os::unix::fs::symlink(dir.join(INDEX_FILE), generation.join(INDEX_FILE)).unwrap();
        assert!(load_index(&generation).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
