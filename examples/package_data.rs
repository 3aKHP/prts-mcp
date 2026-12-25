//! Build-time preparation of a pinned read-only release bundle. This example
//! is not shipped as a management CLI or required on an installed system.
use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};

use prts_mcp_rust::sync::{datasets, validation};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn hash(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buf = [0_u8; 65536];
    loop {
        let count = file.read(&mut buf)?;
        if count == 0 {
            break;
        }
        hash.update(&buf[..count]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("Missing {key}").into())
}

fn inventory(root: &Path, dir: &Path, files: &mut BTreeMap<String, String>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            inventory(root, &path, files)?;
        } else if kind.is_file() {
            let rel = path
                .strip_prefix(root)?
                .to_string_lossy()
                .replace('\\', "/");
            files.insert(rel, hash(&path)?);
        } else {
            return Err(format!("Unexpected bundle file: {}", path.display()).into());
        }
    }
    Ok(())
}

fn check_json_entries(path: &Path) -> Result<usize> {
    let mut archive = zip::ZipArchive::new(fs::File::open(path)?)?;
    let mut count = 0;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let name = entry.name()?.into_owned();
        if !entry.is_dir() && name.ends_with(".json") {
            // serde_json's reader requests individual bytes. Buffer the
            // decompressor while retaining full Value/EOF/CRC validation.
            let _: Value = serde_json::from_reader(BufReader::with_capacity(64 * 1024, &mut entry))
                .map_err(|e| format!("Invalid JSON in {name}: {e}"))?;
            count += 1;
        }
    }
    Ok(count)
}

fn prepare(pin_path: &Path, downloads: &Path, dest: &Path) -> Result<()> {
    if dest.exists() {
        return Err("Bundle output must be a new directory".into());
    }
    let pin: Value = serde_json::from_slice(&fs::read(pin_path)?)?;
    let expected = [
        "manifest.json",
        "zh_CN-excel.zip",
        "zh_CN-levels.zip",
        "zh_CN.zip",
    ];
    let assets = pin["assets"].as_array().ok_or("Missing assets")?;
    if assets.len() != expected.len() {
        return Err("Bundle pin must describe exactly four assets".into());
    }
    for name in expected {
        let matches: Vec<_> = assets
            .iter()
            .filter(|a| a["name"].as_str() == Some(name))
            .collect();
        if matches.len() != 1 {
            return Err(format!("Missing/duplicate pinned asset: {name}").into());
        }
        let asset = matches[0];
        let path = downloads.join(name);
        let size = asset["bytes"].as_u64().ok_or("Missing asset size")?;
        if fs::metadata(&path)?.len() != size || hash(&path)? != text(asset, "sha256")? {
            return Err(format!("Pinned asset checksum/size mismatch: {name}").into());
        }
    }
    let manifest: Value = serde_json::from_slice(&fs::read(downloads.join("manifest.json"))?)?;
    if manifest["contractVersion"] != "prts-mcp-data/v1"
        || manifest["source"]["versionId"] != pin["source_version"]
    {
        return Err("Manifest contract/source version mismatch".into());
    }
    for asset in assets.iter().filter(|a| a["name"] != "manifest.json") {
        let name = text(asset, "name")?;
        if manifest["assets"][name]["sha256"] != asset["sha256"]
            || manifest["assets"][name]["size"] != asset["bytes"]
        {
            return Err(format!("Manifest asset mismatch: {name}").into());
        }
    }
    let excel = downloads.join("zh_CN-excel.zip");
    let levels = downloads.join("zh_CN-levels.zip");
    let story = downloads.join("zh_CN.zip");
    for (path, required) in [
        (&excel, datasets::gamedata_excel().required_files),
        (&levels, datasets::gamedata_levels().required_files),
    ] {
        let missing = validation::validate_archive_zip(path, &required)?;
        if !missing.is_empty() {
            return Err(format!("Invalid {}: {missing:?}", path.display()).into());
        }
    }
    let missing = validation::validate_storyjson_zip(&story)?;
    if !missing.is_empty() {
        return Err(format!("Invalid story archive: {missing:?}").into());
    }
    let json_counts = json!({
        "excel": check_json_entries(&excel)?,
        "levels": check_json_entries(&levels)?,
        "story": check_json_entries(&story)?,
    });
    fs::create_dir_all(dest.join("gamedata"))?;
    fs::create_dir_all(dest.join("gamedata-levels"))?;
    fs::create_dir_all(dest.join("storyjson"))?;
    fs::copy(&excel, dest.join("gamedata/zh_CN-excel.zip"))?;
    fs::copy(&levels, dest.join("gamedata-levels/zh_CN-levels.zip"))?;
    fs::copy(&story, dest.join("storyjson/zh_CN.zip"))?;
    fs::copy(downloads.join("manifest.json"), dest.join("manifest.json"))?;
    let receipt = json!({
        "schema": "prts-mcp-bundle/v2",
        "layout": "archives",
        "productVersion": prts_mcp_rust::SERVER_VERSION,
        "repo": text(&pin, "repo")?,
        "releaseTag": text(&pin, "release_tag")?,
        "sourceVersion": text(&pin, "source_version")?,
        "assets": assets,
        "validatedJsonEntries": json_counts,
    });
    fs::write(
        dest.join("BUNDLE.json"),
        serde_json::to_string_pretty(&receipt)? + "\n",
    )?;
    let mut files = BTreeMap::new();
    inventory(dest, dest, &mut files)?;
    let sums: String = files
        .iter()
        .map(|(p, sha)| format!("{sha}  {p}\n"))
        .collect();
    fs::write(dest.join("SHA256SUMS"), sums)?;
    println!(
        "Validated release bundle: {} files, source {}",
        files.len(),
        text(&pin, "source_version")?
    );
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    if args.len() != 3 {
        return Err(
            "Usage: cargo run --example package_data -- <pin.json> <downloads> <new-output>".into(),
        );
    }
    prepare(&args[0], &args[1], &args[2])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;

    #[test]
    fn buffered_json_validation_rejects_invalid_content_and_crc() -> Result<()> {
        let path = std::env::temp_dir().join(format!("prts-bundle-{}.zip", uuid::Uuid::new_v4()));
        let cases: &[(&[u8], bool)] = &[
            (
                r#"{"text":"中文","values":[null,true,1.5]}"#.as_bytes(),
                true,
            ),
            (b"{} \n\t", true),
            (b"{", false),
            (b"{} []", false),
            (b"1e9999", false),
            (b"\"\xff\"", false),
        ];
        let result = (|| -> Result<()> {
            for (content, valid) in cases {
                let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
                let options =
                    SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
                zip.start_file("data.json", options)?;
                zip.write_all(content)?;
                zip.start_file("ignored.txt", options)?;
                zip.write_all(b"not JSON")?;
                let mut bytes = zip.finish()?.into_inner();
                fs::write(&path, &bytes)?;
                if *valid {
                    assert_eq!(check_json_entries(&path)?, 1);
                } else {
                    let error = check_json_entries(&path).unwrap_err().to_string();
                    assert!(error.contains("Invalid JSON in data.json"), "{error}");
                }
                if content == &b"{} \n\t" {
                    // Change only legal whitespace, leaving syntactically valid
                    // JSON but breaking the ZIP entry's original CRC.
                    let offset = bytes
                        .windows(content.len())
                        .position(|b| b == *content)
                        .unwrap();
                    bytes[offset + 2] = b'\t';
                    fs::write(&path, bytes)?;
                    assert!(check_json_entries(&path).is_err());
                }
            }
            Ok(())
        })();
        fs::remove_file(path)?;
        result
    }

    #[test]
    fn prepare_packages_unextracted_archives_with_v2_bundle_and_five_line_checksums() -> Result<()>
    {
        let root = std::env::temp_dir().join(format!("prts-pkg-{}", uuid::Uuid::new_v4()));
        let downloads = root.join("downloads");
        let dest = root.join("bundle");
        fs::create_dir_all(&downloads)?;

        let result = (|| -> Result<()> {
            let write_zip = |path: &Path, entries: &[(&str, &[u8])]| -> Result<()> {
                let mut zip = zip::ZipWriter::new(fs::File::create(path)?);
                let options = SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated);
                for (name, bytes) in entries {
                    zip.start_file(*name, options)?;
                    zip.write_all(bytes)?;
                }
                zip.finish()?;
                Ok(())
            };

            let excel_req = datasets::gamedata_excel().required_files;
            let excel_entries: Vec<(&str, &[u8])> =
                excel_req.iter().map(|f| (f.as_str(), &b"{}"[..])).collect();
            let excel_path = downloads.join("zh_CN-excel.zip");
            write_zip(&excel_path, &excel_entries)?;

            let levels_req = datasets::gamedata_levels().required_files;
            let levels_entries: Vec<(&str, &[u8])> = levels_req
                .iter()
                .map(|f| (f.as_str(), &b"{}"[..]))
                .collect();
            let levels_path = downloads.join("zh_CN-levels.zip");
            write_zip(&levels_path, &levels_entries)?;

            let story_path = downloads.join("zh_CN.zip");
            write_zip(
                &story_path,
                &[
                    (
                        "zh_CN/gamedata/excel/story_review_table.json",
                        br#"{"ev1":{"infoUnlockDatas":[{"storyTxt":"ev1_1"}]}}"#,
                    ),
                    ("zh_CN/storyinfo.json", b"{}"),
                    ("zh_CN/gamedata/story/ev1_1.json", b"{}"),
                ],
            )?;

            let asset_meta = |name: &str| -> Result<(u64, String)> {
                let p = downloads.join(name);
                Ok((fs::metadata(&p)?.len(), hash(&p)?))
            };
            let (excel_len, excel_sha) = asset_meta("zh_CN-excel.zip")?;
            let (levels_len, levels_sha) = asset_meta("zh_CN-levels.zip")?;
            let (story_len, story_sha) = asset_meta("zh_CN.zip")?;

            let manifest = json!({
                "contractVersion": "prts-mcp-data/v1",
                "source": { "versionId": "test-ver-1" },
                "assets": {
                    "zh_CN-excel.zip": { "size": excel_len, "sha256": excel_sha },
                    "zh_CN-levels.zip": { "size": levels_len, "sha256": levels_sha },
                    "zh_CN.zip": { "size": story_len, "sha256": story_sha },
                }
            });
            let manifest_path = downloads.join("manifest.json");
            fs::write(&manifest_path, serde_json::to_string_pretty(&manifest)?)?;
            let (manifest_len, manifest_sha) = asset_meta("manifest.json")?;

            let pin = json!({
                "repo": "3aKHP/arknights-data-pipeline",
                "release_tag": "datarev-test",
                "source_version": "test-ver-1",
                "assets": [
                    { "name": "manifest.json", "bytes": manifest_len, "sha256": manifest_sha },
                    { "name": "zh_CN-excel.zip", "bytes": excel_len, "sha256": excel_sha },
                    { "name": "zh_CN-levels.zip", "bytes": levels_len, "sha256": levels_sha },
                    { "name": "zh_CN.zip", "bytes": story_len, "sha256": story_sha },
                ]
            });
            let pin_path = root.join("data-release.json");
            fs::write(&pin_path, serde_json::to_string_pretty(&pin)?)?;

            prepare(&pin_path, &downloads, &dest)?;

            // Archives copied verbatim, no extracted JSON files under gamedata/ or gamedata-levels/.
            assert_eq!(
                fs::read(dest.join("gamedata/zh_CN-excel.zip"))?,
                fs::read(&excel_path)?
            );
            assert_eq!(
                fs::read(dest.join("gamedata-levels/zh_CN-levels.zip"))?,
                fs::read(&levels_path)?
            );
            assert_eq!(
                fs::read(dest.join("storyjson/zh_CN.zip"))?,
                fs::read(&story_path)?
            );
            assert_eq!(fs::read_dir(dest.join("gamedata"))?.count(), 1);
            assert_eq!(fs::read_dir(dest.join("gamedata-levels"))?.count(), 1);

            let bundle: Value = serde_json::from_slice(&fs::read(dest.join("BUNDLE.json"))?)?;
            assert_eq!(bundle["schema"], "prts-mcp-bundle/v2");
            assert_eq!(bundle["layout"], "archives");
            assert_eq!(bundle["productVersion"], prts_mcp_rust::SERVER_VERSION);
            assert_eq!(bundle["repo"], "3aKHP/arknights-data-pipeline");
            assert_eq!(bundle["releaseTag"], "datarev-test");
            assert_eq!(bundle["sourceVersion"], "test-ver-1");
            assert_eq!(bundle["validatedJsonEntries"]["excel"], excel_req.len());
            assert_eq!(bundle["validatedJsonEntries"]["levels"], levels_req.len());
            assert_eq!(bundle["validatedJsonEntries"]["story"], 3);

            let sums = fs::read_to_string(dest.join("SHA256SUMS"))?;
            let lines: Vec<_> = sums.lines().collect();
            assert_eq!(lines.len(), 5, "expected 5 SHA256SUMS entries: {sums}");
            let expected_paths = [
                "BUNDLE.json",
                "gamedata-levels/zh_CN-levels.zip",
                "gamedata/zh_CN-excel.zip",
                "manifest.json",
                "storyjson/zh_CN.zip",
            ];
            for (line, expected_rel) in lines.iter().zip(expected_paths.iter()) {
                let (digest, rel) = line.split_once("  ").expect("sha256sum format");
                assert_eq!(rel, *expected_rel);
                assert_eq!(digest, hash(&dest.join(rel))?);
            }
            Ok(())
        })();
        let _ = fs::remove_dir_all(&root);
        result
    }
}
