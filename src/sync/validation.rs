//! Dispatch ZIP checks for release synchronization.
use super::types::{SyncError, ZipValidator};
pub use crate::storage::zip_validation::{validate_archive_zip, validate_storyjson_zip};
use std::path::Path;

/// Zip validation dispatched by the spec's validator kind.
pub fn zip_missing_entries(
    zip_path: &Path,
    validator: &ZipValidator,
) -> Result<Vec<String>, SyncError> {
    match validator {
        // TS `spec.validateZip?.(path) ?? []`: no validator means the zip is
        // never even opened — a garbage file counts as "ok".
        ZipValidator::None => Ok(Vec::new()),
        ZipValidator::StoryJson => validate_storyjson_zip(zip_path).map_err(SyncError::Message),
        ZipValidator::Archive(required) => {
            validate_archive_zip(zip_path, required).map_err(SyncError::Message)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{write_zip_entries, ZipStore};

    fn temp_zip(name: &str, entries: &[(&str, &[u8])]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("prts-syncval-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let zip_path = dir.join("pack.zip");
        write_zip_entries(&zip_path, entries).unwrap();
        zip_path
    }

    #[test]
    fn oversized_zip_member_is_rejected_before_publication_or_read() {
        use crate::storage::JsonStore;
        let path = temp_zip("oversize", &[("required.json", b"{}")]);
        let mut bytes = std::fs::read(&path).unwrap();
        // Patch the uncompressed length in both local and central headers.
        let central = bytes.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
        for offset in [22, central + 24] {
            bytes[offset..offset + 4].copy_from_slice(&(128_u32 * 1024 * 1024 + 1).to_le_bytes());
        }
        std::fs::write(&path, bytes).unwrap();
        let validator = ZipValidator::Archive(vec!["required.json".into()]);
        let root = path.parent().unwrap();
        let errors = [
            zip_missing_entries(&path, &validator)
                .unwrap_err()
                .to_string(),
            super::super::activation::safe_extract_zip(&path, root)
                .unwrap_err()
                .to_string(),
            ZipStore::new(&path)
                .read_json("required.json")
                .unwrap_err()
                .to_string(),
        ];
        for error in errors {
            assert!(error.contains("byte limit"), "{error}");
        }
        assert!(!root.join("required.json").exists());
        assert!(!root.join("required.json.tmp").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn archive_admission_and_extraction_reject_unsafe_optional_members() {
        for name in [
            "C:/escape",
            "folder/a:stream",
            "folder/../file",
            "/absolute",
            "bad:dir/",
            "a\\..\\b",
            "a//b",
            "a/./b",
            "nul\0file",
        ] {
            let zip = temp_zip("unsafe-path", &[("required.json", b"{}"), (name, b"{}")]);
            let root = zip.parent().unwrap();
            assert!(
                validate_archive_zip(&zip, &["required.json".into()]).is_err(),
                "{name:?}"
            );
            assert!(validate_storyjson_zip(&zip).is_err(), "{name:?}");
            assert!(
                super::super::activation::safe_extract_zip(&zip, root).is_err(),
                "{name:?}"
            );
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn archive_validation_lists_missing_required_files() {
        let zip = temp_zip(
            "archive",
            &[("zh_CN/gamedata/levels/enemydata/enemy_database.json", b"{}")],
        );
        let required = vec![
            "zh_CN/gamedata/levels/enemydata/enemy_database.json".to_string(),
            "zh_CN/gamedata/excel/character_table.json".to_string(),
        ];
        let missing = validate_archive_zip(&zip, &required).unwrap();
        assert_eq!(missing, vec!["zh_CN/gamedata/excel/character_table.json"]);
        // Directory entries do not satisfy file requirements.
        assert!(validate_archive_zip(&zip, &[]).unwrap().is_empty());
        assert!(validate_archive_zip(&zip, &["zh_CN/".to_string()])
            .unwrap()
            .contains(&"zh_CN/".to_string()));
    }

    #[test]
    fn archive_validation_does_not_accept_unreadable_required_member() {
        let zip = temp_zip("bad-local-header", &[("required.json", b"{}")]);
        let mut bytes = std::fs::read(&zip).unwrap();
        bytes[..4].copy_from_slice(b"NOPE");
        std::fs::write(&zip, bytes).unwrap();
        assert_eq!(
            validate_archive_zip(&zip, &["required.json".into()]).unwrap(),
            vec!["required.json"]
        );
    }

    #[test]
    fn archive_validation_reports_invalid_zip() {
        let dir = std::env::temp_dir().join(format!("prts-syncval-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bad = dir.join("bad.zip");
        std::fs::write(&bad, "not a zip").unwrap();
        let err = validate_archive_zip(&bad, &[]).unwrap_err();
        assert!(err.starts_with("bad.zip is not a valid zip: "), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn story_validation_walks_review_table_chapters() {
        let review = serde_json::json!({
            "act_1": {"infoUnlockDatas": [{"storyTxt": "act_1_1"}, {"storyTxt": ""}]},
            "act_2": {"infoUnlockDatas": [{"storyTxt": "act_2_1"}]},
        });
        let review_text = serde_json::to_string(&review).unwrap();
        let zip = temp_zip(
            "story-ok",
            &[
                (
                    "zh_CN/gamedata/excel/story_review_table.json",
                    review_text.as_bytes(),
                ),
                ("zh_CN/storyinfo.json", b"{}"),
                ("zh_CN/gamedata/story/act_1_1.json", b"{}"),
                ("zh_CN/gamedata/story/act_2_1.json", b"{}"),
            ],
        );
        assert!(validate_storyjson_zip(&zip).unwrap().is_empty());

        let zip = temp_zip(
            "story-missing-chapter",
            &[
                (
                    "zh_CN/gamedata/excel/story_review_table.json",
                    review_text.as_bytes(),
                ),
                ("zh_CN/storyinfo.json", b"{}"),
                ("zh_CN/gamedata/story/act_1_1.json", b"{}"),
            ],
        );
        let missing = validate_storyjson_zip(&zip).unwrap();
        assert_eq!(missing, vec!["zh_CN/gamedata/story/act_2_1.json"]);
    }

    #[test]
    fn story_validation_checks_supplement_catalog() {
        let review = serde_json::json!({"act": {"infoUnlockDatas": [{"storyTxt": "a"}]}});
        let supplement = serde_json::json!({
            "events": [{"chapters": [{"key": "rogue_1"}, {"key": "rogue_2"}]}],
        });
        let review_text = serde_json::to_string(&review).unwrap();
        let supplement_text = serde_json::to_string(&supplement).unwrap();
        let zip = temp_zip(
            "story-supp",
            &[
                (
                    "zh_CN/gamedata/excel/story_review_table.json",
                    review_text.as_bytes(),
                ),
                ("zh_CN/storyinfo.json", b"{}"),
                ("zh_CN/gamedata/story/a.json", b"{}"),
                ("zh_CN/gamedata/story/rogue_1.json", b"{}"),
                ("zh_CN/story_supplement.json", supplement_text.as_bytes()),
            ],
        );
        let missing = validate_storyjson_zip(&zip).unwrap();
        assert_eq!(missing, vec!["zh_CN/gamedata/story/rogue_2.json"]);

        // Old packs without the supplement are unaffected.
        let zip = temp_zip(
            "story-nosupp",
            &[
                (
                    "zh_CN/gamedata/excel/story_review_table.json",
                    review_text.as_bytes(),
                ),
                ("zh_CN/storyinfo.json", b"{}"),
                ("zh_CN/gamedata/story/a.json", b"{}"),
            ],
        );
        assert!(validate_storyjson_zip(&zip).unwrap().is_empty());
    }

    #[test]
    fn story_validation_flags_unreadable_tables() {
        let zip = temp_zip(
            "story-badtable",
            &[
                ("zh_CN/gamedata/excel/story_review_table.json", b"{broken"),
                ("zh_CN/storyinfo.json", b"{}"),
            ],
        );
        let missing = validate_storyjson_zip(&zip).unwrap();
        assert!(missing
            .iter()
            .any(|m| m.starts_with("zh_CN/gamedata/excel/story_review_table.json is unreadable")));

        let zip = temp_zip(
            "story-badsupp",
            &[
                ("zh_CN/gamedata/excel/story_review_table.json", br#"{}"#),
                ("zh_CN/storyinfo.json", b"{}"),
                ("zh_CN/story_supplement.json", br#"{"events": 5}"#),
            ],
        );
        let missing = validate_storyjson_zip(&zip).unwrap();
        assert!(missing.iter().any(|m| m.ends_with("events is not a list")));
    }
}
