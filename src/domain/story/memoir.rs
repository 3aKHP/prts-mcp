//! Operator memoir discovery — port of TS `data/storyMemoir.ts`.

use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{json, Map, Value};

use super::reader::{CHARDICT, STORY_REVIEW_TABLE};
use crate::domain::datasets::Datasets;
use crate::storage::{JsonStore, ZipStore};

// At most one pinned archive per view, even if its path is replaced in place.
struct SharedCharDict {
    identity: String,
    data: Arc<Map<String, Value>>,
}

type CharDictSlot = Mutex<Option<SharedCharDict>>;

fn read_char_dict(store: &ZipStore) -> Result<Map<String, Value>, String> {
    crate::text::cancellation::check()?;
    let exists = match store.exists(CHARDICT) {
        Ok(exists) => exists,
        Err(error) => {
            crate::text::cancellation::check()?;
            if !error.is_permanent_entry_error() {
                return Err(error.to_string());
            }
            false
        }
    };
    if !exists {
        return Ok(Map::new());
    }
    crate::text::cancellation::check()?;
    match store.read_json(CHARDICT) {
        Ok(Value::Object(dict)) => Ok(dict),
        Ok(_) => Ok(Map::new()),
        Err(error) => {
            crate::text::cancellation::check()?;
            if !error.is_permanent_entry_error() {
                return Err(error.to_string());
            }
            Ok(Map::new())
        }
    }
}

fn load_char_dict_checked(
    store: &ZipStore,
    datasets: Option<&Datasets>,
) -> Result<Arc<Map<String, Value>>, String> {
    crate::text::cancellation::check()?;
    if store.uses_database() {
        return store.cached_object(CHARDICT, || read_char_dict(store));
    }
    let Some(datasets) = datasets else {
        return read_char_dict(store).map(Arc::new);
    };
    let Some(identity) = store.opened_identity()? else {
        return read_char_dict(store).map(Arc::new);
    };
    let slot = datasets.get_or_init_state::<CharDictSlot>("story:chardict");
    let previous = {
        let guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = guard.as_ref().filter(|v| v.identity == identity) {
            return Ok(Arc::clone(&hit.data));
        }
        guard.as_ref().map(|v| v.identity.clone())
    };
    let data = Arc::new(read_char_dict(store)?);
    if !store.is_superseded() {
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = guard.as_ref().filter(|v| v.identity == identity) {
            return Ok(Arc::clone(&hit.data));
        }
        // The filesystem probe runs outside the lock. A newer archive may
        // have published in the meantime, so replace only the observed slot.
        if guard.as_ref().map(|v| &v.identity) == previous.as_ref() {
            *guard = Some(SharedCharDict {
                identity,
                data: Arc::clone(&data),
            });
        }
    }
    Ok(data)
}

pub fn load_char_dict(_zip_path: &Path, store: &ZipStore) -> Arc<Map<String, Value>> {
    load_char_dict_checked(store, None).unwrap_or_default()
}

fn resolve_operator_code(char_dict: &Map<String, Value>, operator_name: &str) -> Option<String> {
    char_dict
        .iter()
        .find(|(_, info)| info.get("name").and_then(Value::as_str) == Some(operator_name))
        .map(|(code, _)| code.clone())
}

/// `buildOperatorMemoirsFromStore`: Err is the thrown message.
pub fn build_operator_memoirs(zip_path: &Path, operator_name: &str) -> Result<Value, String> {
    let store = ZipStore::new(zip_path);
    build_operator_memoirs_from_store(&store, operator_name, None)
}

pub(crate) fn build_operator_memoirs_from_store(
    store: &ZipStore,
    operator_name: &str,
    datasets: Option<&Datasets>,
) -> Result<Value, String> {
    let char_dict = load_char_dict_checked(store, datasets)?;
    if char_dict.is_empty() {
        return Err("chardict.json 未在 story zip 中找到。".to_string());
    }
    let Some(code) = resolve_operator_code(&char_dict, operator_name) else {
        return Err(format!(
            "未找到干员名称 '{operator_name}' 对应的内部代码。请使用游戏内中文名称。"
        ));
    };
    let operator_id = char_dict
        .get(&code)
        .and_then(|info| info.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let table = store
        .read_json(STORY_REVIEW_TABLE)
        .map_err(|e| e.to_string())?;
    let table = match table {
        Value::Object(table) => table,
        _ => Map::new(),
    };
    let prefix = format!("story_{code}_set_");
    let mut memoir_events: Vec<&String> = table
        .keys()
        .filter(|eid| eid.starts_with(&prefix))
        .collect();
    memoir_events.sort_by_key(|eid| {
        eid.rsplit('_')
            .next()
            .and_then(|n| n.parse::<i64>().ok())
            .unwrap_or(0)
    });

    if memoir_events.is_empty() {
        return Err(format!(
            "干员 '{operator_name}' (code={code}) 暂无密录数据。"
        ));
    }

    let mut chapters: Vec<Value> = Vec::new();
    for event_id in memoir_events {
        let entry = &table[event_id];
        let mut datas: Vec<&Value> = entry
            .get("infoUnlockDatas")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[])
            .iter()
            .collect();
        datas.sort_by(|a, b| {
            let sa = a.get("storySort").and_then(Value::as_f64).unwrap_or(0.0);
            let sb = b.get("storySort").and_then(Value::as_f64).unwrap_or(0.0);
            sa.partial_cmp(&sb).unwrap_or(std::cmp::Ordering::Equal)
        });
        for d in datas {
            let story_txt = d.get("storyTxt").and_then(Value::as_str).unwrap_or("");
            if story_txt.is_empty() {
                continue;
            }
            chapters.push(json!({
                "story_code": d.get("storyCode").and_then(Value::as_str).unwrap_or(""),
                "story_name": d.get("storyName").and_then(Value::as_str).unwrap_or(""),
                "story_key": story_txt,
            }));
        }
    }

    let total = chapters.len();
    Ok(json!({
        "operator_name": operator_name,
        "internal_code": code,
        "operator_id": operator_id,
        "total": total,
        "chapters": chapters,
    }))
}

pub fn render_operator_memoirs(data: &Value) -> String {
    let mut lines = vec![
        format!(
            "# {}（code: {}，id: {}）",
            data["operator_name"].as_str().unwrap_or(""),
            data["internal_code"].as_str().unwrap_or(""),
            data["operator_id"].as_str().unwrap_or("")
        ),
        format!("共 {} 章密录\n", data["total"].as_i64().unwrap_or(0)),
    ];
    for ch in data["chapters"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        lines.push(format!(
            "- {} {}（key: {}）",
            ch["story_code"].as_str().unwrap_or(""),
            ch["story_name"].as_str().unwrap_or(""),
            ch["story_key"].as_str().unwrap_or("")
        ));
    }
    lines.join("\n")
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::Write;

    fn database(path: &Path, code: &str) {
        let db = rusqlite::Connection::open(path).unwrap();
        db.execute_batch(include_str!("../../../contracts/sqlite-schema-v1.sql"))
            .unwrap();
        for (key, value) in [
            ("sources_complete", "1"),
            ("derived_complete", "1"),
            ("contract", crate::storage::sqlite::CONTRACT),
            ("index_version", "1"),
            ("language", "zh_CN"),
        ] {
            db.execute("INSERT INTO meta VALUES(?1,?2)", [key, value])
                .unwrap();
        }
        for (path, value) in [
            (
                CHARDICT,
                json!({code:{"name":"测试干员","id":format!("char_{code}")}}),
            ),
            (
                STORY_REVIEW_TABLE,
                json!({format!("story_{code}_set_1"):{"infoUnlockDatas":[{"storyTxt":code}]}}),
            ),
        ] {
            let bytes = serde_json::to_vec(&value).unwrap();
            let mut hash = crate::storage::digest::Sha256::new();
            hash.update(&bytes);
            let hash = hash.finish();
            let mut body =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            body.write_all(&bytes).unwrap();
            db.execute(
                "INSERT INTO source_blobs VALUES(?1,?2,?3)",
                rusqlite::params![hash, bytes.len() as i64, body.finish().unwrap()],
            )
            .unwrap();
            db.execute("INSERT INTO sources VALUES('story',?1,?2)", [path, &hash])
                .unwrap();
        }
    }

    #[test]
    fn zip_dictionary_follows_open_file_and_view_generation() {
        let root = std::env::temp_dir().join(format!("prts-memoir-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("story.zip");
        let replacement = root.join("new.zip");
        for (file, bytes) in [(&path, br#"{"aa":1}"#), (&replacement, br#"{"bb":1}"#)] {
            crate::storage::write_zip_entries(file, &[(CHARDICT, bytes)]).unwrap();
        }
        let before = std::fs::metadata(&path).unwrap();
        assert_eq!(before.len(), std::fs::metadata(&replacement).unwrap().len());
        filetime::set_file_mtime(
            &replacement,
            filetime::FileTime::from_last_modification_time(&before),
        )
        .unwrap();
        let ds = Datasets::new();
        let old = ZipStore::new(&path);
        let first = std::thread::scope(|scope| {
            let loads: Vec<_> = (0..4)
                .map(|_| {
                    scope
                        .spawn(|| load_char_dict_checked(&ZipStore::new(&path), Some(&ds)).unwrap())
                })
                .collect();
            let dicts: Vec<_> = loads.into_iter().map(|h| h.join().unwrap()).collect();
            assert!(dicts.iter().all(|dict| Arc::ptr_eq(dict, &dicts[0])));
            Arc::clone(&dicts[0])
        });
        let hit = load_char_dict_checked(&ZipStore::new(&path), Some(&ds)).unwrap();
        assert!(Arc::ptr_eq(&first, &hit));
        let next = Datasets::new();
        let fresh = load_char_dict_checked(&old, Some(&next)).unwrap();
        assert!(!Arc::ptr_eq(&first, &fresh));
        std::fs::rename(replacement, &path).unwrap();
        let new = ZipStore::new(&path);
        let current = load_char_dict_checked(&new, Some(&ds)).unwrap();
        assert!(current.contains_key("bb"));
        assert!(load_char_dict_checked(&old, Some(&ds))
            .unwrap()
            .contains_key("aa"));
        assert!(Arc::ptr_eq(
            &current,
            &load_char_dict_checked(&new, Some(&ds)).unwrap()
        ));
        drop((old, new));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn sqlite_memoirs_follow_the_pinned_generation_after_path_replacement() {
        let root = std::env::temp_dir().join(format!("prts-memoir-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("data.sqlite");
        database(&path, "old");
        let old = ZipStore::from_database(crate::storage::sqlite::GameDb::open(&path).unwrap());
        let replacement = root.join("replacement.sqlite");
        database(&replacement, "new");
        std::fs::rename(replacement, &path).unwrap();

        // The old reader first loads its dictionary after the path has changed.
        let memoir = build_operator_memoirs_from_store(&old, "测试干员", None).unwrap();
        assert_eq!(memoir["internal_code"], "old");
        let new = ZipStore::from_database(crate::storage::sqlite::GameDb::open(&path).unwrap());
        let memoir = build_operator_memoirs_from_store(&new, "测试干员", None).unwrap();
        assert_eq!(memoir["internal_code"], "new");
        assert_eq!(memoir["operator_id"], "char_new");
        assert_eq!(memoir["chapters"][0]["story_key"], "new");
        let memoir = build_operator_memoirs_from_store(&old, "测试干员", None).unwrap();
        assert_eq!(memoir["internal_code"], "old");
        drop((old, new));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cancelled_memoir_read_does_not_cache_empty_chardict() {
        use std::sync::atomic::AtomicBool;
        let root =
            std::env::temp_dir().join(format!("prts-memoir-cancel-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();

        // 1) SQLite backend: cancelled cold read must not populate cached_object with an empty map.
        let db_path = root.join("data.sqlite");
        database(&db_path, "ami");
        let db_store =
            ZipStore::from_database(crate::storage::sqlite::GameDb::open(&db_path).unwrap());
        let token = Arc::new(AtomicBool::new(true));
        let _scope = crate::text::cancellation::Scope::enter(token);
        assert!(build_operator_memoirs_from_store(&db_store, "测试干员", None).is_err());
        drop(_scope);
        let memoir = build_operator_memoirs_from_store(&db_store, "测试干员", None)
            .expect("subsequent uncancelled SQLite memoir read must succeed");
        assert_eq!(memoir["internal_code"], "ami");

        // 2) ZIP backend: cancelled cold read must not populate the generation cache with an empty map.
        let zip_path = root.join("story.zip");
        crate::storage::write_zip_entries(
            &zip_path,
            &[
                (
                    CHARDICT,
                    r#"{"ami":{"name":"测试干员","id":"char_ami"}}"#.as_bytes(),
                ),
                (
                    STORY_REVIEW_TABLE,
                    br#"{"story_ami_set_1":{"infoUnlockDatas":[{"storyTxt":"ami"}]}}"#,
                ),
            ],
        )
        .unwrap();
        let zip_store = ZipStore::new(&zip_path);
        let ds = Datasets::new();
        let token = Arc::new(AtomicBool::new(true));
        let _scope = crate::text::cancellation::Scope::enter(token);
        assert!(build_operator_memoirs_from_store(&zip_store, "测试干员", Some(&ds)).is_err());
        drop(_scope);
        let memoir = build_operator_memoirs_from_store(&zip_store, "测试干员", Some(&ds))
            .expect("subsequent uncancelled ZIP memoir read must succeed");
        assert_eq!(memoir["internal_code"], "ami");

        drop((db_store, zip_store));
        std::fs::remove_dir_all(root).unwrap();
    }
}
