use std::{fs, process::Command};
struct Fixture(std::path::PathBuf);
impl Fixture {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("prts-cli-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&p).unwrap();
        Self(p)
    }
    fn command(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_prtsctl"));
        c.env_clear()
            .env("HOME", &self.0)
            .env("USERPROFILE", &self.0)
            .env("APPDATA", &self.0)
            .env("XDG_CONFIG_HOME", &self.0)
            .env("XDG_DATA_HOME", self.0.join("data"));
        c
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
#[test]
fn config_set_creates_missing_runtime_table() {
    let f = Fixture::new();
    let path = f.0.join("minimal.toml");
    fs::write(&path, "schema_version = 1 # kept\n").unwrap();
    let output = f
        .command()
        .arg("--config")
        .arg(&path)
        .args(["config", "set", "runtime.IMAGES_ENABLED", "false"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = fs::read_to_string(path).unwrap();
    assert!(text.contains("# kept"));
    assert!(text.contains("[runtime]"));
    assert!(text.contains("IMAGES_ENABLED = false"));
}

#[test]
fn malformed_github_token_fails_before_network_and_is_redacted() {
    let f = Fixture::new();
    for args in [
        ["config", "validate"],
        ["doctor", "--network"],
        ["data", "sync"],
    ] {
        let output = f
            .command()
            .env("GITHUB_TOKEN", "secret-needle\r\nBroken")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        let message = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(message.contains("GITHUB_TOKEN"));
        assert!(!message.contains("secret-needle"));
    }
}
#[cfg(unix)]
#[test]
fn non_unicode_token_cannot_fall_back_to_a_file_or_anonymous_access() {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};
    let f = Fixture::new();
    let path = f.0.join("settings.toml");
    fs::write(
        &path,
        "schema_version=1\n[runtime]\nGITHUB_TOKEN='synthetic-fallback'\n",
    )
    .unwrap();
    let mut cli = f.command();
    cli.arg("--config").arg(&path).args(["config", "validate"]);
    let mut server = Command::new(env!("CARGO_BIN_EXE_prts-mcp"));
    server
        .env_clear()
        .env("HOME", &f.0)
        .env("PRTS_TRANSPORT", "stdio")
        .env("GAMEDATA_PATH", &f.0)
        .env("STORYJSON_PATH", f.0.join("story.zip"))
        .env("IMAGES_ENABLED", "false");
    for mut command in [cli, server] {
        let output = command
            .env(
                "GITHUB_TOKEN",
                OsString::from_vec(b"synthetic-env\xff".to_vec()),
            )
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        let message = [output.stdout, output.stderr].concat();
        let message = String::from_utf8_lossy(&message);
        assert!(message.contains("GITHUB_TOKEN"));
        assert!(!message.contains("synthetic-"));
    }
}

#[test]
fn help_ignores_bad_configuration_and_never_initializes_data() {
    let f = Fixture::new();
    let o = f
        .command()
        .env("PRTS_DATA_BACKEND", "invalid")
        .args(["--help"])
        .output()
        .unwrap();
    assert!(o.status.success());
    assert!(!f.0.join("data").exists());
}
#[test]
fn edits_can_repair_a_bad_field_but_reject_other_invalid_content() {
    let f = Fixture::new();
    let path = f.0.join("repair.toml");
    for args in [
        vec!["config", "set", "PORT", "3000"],
        vec!["config", "unset", "PORT"],
    ] {
        fs::write(&path, "schema_version=1\n[runtime]\nPORT='oops'\n").unwrap();
        let out = f
            .command()
            .arg("--config")
            .arg(&path)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(!fs::read_to_string(&path).unwrap().contains("oops"));
    }
    for invalid in [
        "schema_version=1\n[runtime]\nPORT='oops'\nLOCAL_IMAGE='invalid'\n",
        "schema_version=1\nruntime='invalid'\n",
    ] {
        fs::write(&path, invalid).unwrap();
        let out = f
            .command()
            .arg("--config")
            .arg(&path)
            .args(["config", "set", "PORT", "3000"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        assert_eq!(fs::read_to_string(&path).unwrap(), invalid);
    }
}
#[test]
fn explicit_missing_config_fails_even_with_equals_syntax() {
    let f = Fixture::new();
    let o = f
        .command()
        .arg(format!("--config={}", f.0.join("missing.toml").display()))
        .args(["config", "show", "-o", "json"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2));
    assert!(o.stdout.is_empty());
}
#[test]
fn environment_names_follow_platform_case_rules() {
    let f = Fixture::new();
    let path = f.0.join("case.toml");
    fs::write(&path, "schema_version=1\n[runtime]\nPORT=3100\n").unwrap();
    let out = f
        .command()
        .arg("--config")
        .arg(&path)
        .env("pOrT", "3200")
        .env("prts_data_backend", "json")
        .env("prts_transport", "stdio")
        .env("https_proxy", "http://127.0.0.1:9")
        .args(["config", "show", "-o", "json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let fields = report["fields"].as_array().unwrap();
    let field = |key: &str| fields.iter().find(|v| v["key"] == key).unwrap();
    assert_eq!(
        field("PORT")["value"],
        if cfg!(windows) { 3200 } else { 3100 }
    );
    assert_eq!(
        field("PORT")["source"],
        if cfg!(windows) { "environment" } else { "file" }
    );
    assert_eq!(
        field("PRTS_DATA_BACKEND")["value"],
        if cfg!(windows) { "json" } else { "sqlite" }
    );
    assert_eq!(
        field("PRTS_TRANSPORT")["value"],
        if cfg!(windows) { "stdio" } else { "http" }
    );
    let proxy = report["network_environment"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["key"] == "HTTPS_PROXY")
        .unwrap();
    assert_eq!(proxy["configured"], cfg!(windows));
}
#[test]
fn edits_preserve_comments_and_environment_overrides() {
    let f = Fixture::new();
    let p = f.0.join("settings.toml");
    fs::write(
        &p,
        "schema_version = 1\n[runtime]\n# retained\nHOST = 'localhost'\n",
    )
    .unwrap();
    let o = f
        .command()
        .arg("--config")
        .arg(&p)
        .args(["config", "set", "PORT", "3100", "-o", "json"])
        .output()
        .unwrap();
    assert!(o.status.success(), "{:?}", o);
    assert!(fs::read_to_string(&p).unwrap().contains("# retained"));
    let o = f
        .command()
        .env("PORT", "3200")
        .arg("--config")
        .arg(&p)
        .args(["config", "show", "-o", "json"])
        .output()
        .unwrap();
    assert!(o.status.success());
    let value: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let field = value["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["key"] == "PORT")
        .unwrap();
    assert_eq!(field["value"], 3200);
    assert_eq!(field["source"], "environment");
    assert!(!f.0.join("data").exists());
}
#[test]
fn dry_run_creates_neither_directory_nor_lock() {
    let f = Fixture::new();
    let root = f.0.join("absent");
    let o = f
        .command()
        .arg("--config")
        .arg(root.join("config.toml"))
        .args(["config", "init", "--dry-run"])
        .output()
        .unwrap();
    assert!(o.status.success());
    assert!(!root.exists());
}
#[test]
fn legacy_help_does_not_parse_bad_runtime_environment() {
    let o = Command::new(env!("CARGO_BIN_EXE_prts-mcp"))
        .env("PRTS_DATA_BACKEND", "bad")
        .arg("--version")
        .output()
        .unwrap();
    assert!(o.status.success());
    assert!(String::from_utf8_lossy(&o.stdout).contains(env!("CARGO_PKG_VERSION")));
}

#[test]
fn file_types_are_strict_even_when_environment_overrides_them() {
    let f = Fixture::new();
    let p = f.0.join("settings.toml");
    for content in [
        "PORT = '3000'",
        "LOCAL_IMAGE = 'true'",
        "GAMEDATA_PATH = ''",
        "PRTS_DATA_SOURCE_REPO = 'not/a/repo'",
        "UNKNOWN = true",
    ] {
        fs::write(&p, format!("schema_version = 1\n[runtime]\n{content}\n")).unwrap();
        let o = f
            .command()
            .env("PORT", "3000")
            .arg("--config")
            .arg(&p)
            .args(["config", "validate"])
            .output()
            .unwrap();
        assert_eq!(o.status.code(), Some(2), "{content}: {o:?}");
        assert!(o.stdout.is_empty());
    }
}
#[test]
fn effective_defaults_fallbacks_and_secrets_are_reported() {
    let f = Fixture::new();
    let o = f
        .command()
        .env("GITHUB_TOKEN", "secret-needle")
        .env("HTTPS_PROXY", "https://user:secret-needle@example.invalid")
        .env("PRTS_AUTO_SYNC_INTERVAL_SECONDS", "invalid")
        .env("PRTS_OUTPUT_CHANNEL", "invalid")
        .args(["config", "show", "-o", "json"])
        .output()
        .unwrap();
    assert!(o.status.success());
    assert!(!String::from_utf8_lossy(&o.stdout).contains("secret-needle"));
    let report: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let field = |k: &str| {
        report["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["key"] == k)
            .unwrap()
    };
    assert_eq!(field("PRTS_AUTO_SYNC_INTERVAL_SECONDS")["value"], 3600);
    assert_eq!(field("PRTS_OUTPUT_CHANNEL")["value"], "content");
    assert_eq!(field("PORT")["value"], 3000);
    assert_eq!(field("IMAGES_ENABLED")["value"], true);
    assert_eq!(field("GITHUB_TOKEN")["value"], "[redacted]");
}
#[test]
fn edits_validate_cross_field_conflicts_and_keep_original_file() {
    let f = Fixture::new();
    let p = f.0.join("settings.toml");
    let original = "schema_version = 1\n[runtime]\nPRTS_DATA_BACKEND = 'json'\n";
    fs::write(&p, original).unwrap();
    let o = f
        .command()
        .arg("--config")
        .arg(&p)
        .args(["config", "set", "PRTS_DATA_DB", "db.sqlite"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2));
    assert_eq!(fs::read_to_string(&p).unwrap(), original);
}
#[test]
fn init_template_is_valid_and_does_not_copy_environment() {
    let f = Fixture::new();
    let p = f.0.join("settings.toml");
    let o = f
        .command()
        .env("GITHUB_TOKEN", "secret-needle")
        .arg("--config")
        .arg(&p)
        .args(["config", "init"])
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    let content = fs::read_to_string(&p).unwrap();
    assert!(!content.contains("secret-needle"));
    assert!(content.contains("PRTS_DATA_BACKEND"));
    let o = f
        .command()
        .arg("--config")
        .arg(&p)
        .args(["config", "validate"])
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
}

#[test]
fn concurrent_configuration_edits_do_not_lose_updates() {
    let f = Fixture::new();
    let p = f.0.join("shared.toml");
    fs::write(&p, "schema_version = 1\n[runtime]\n# retained comment\n").unwrap();
    let mut a = f
        .command()
        .arg("--config")
        .arg(&p)
        .args(["config", "set", "HOST", "localhost"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut b = f
        .command()
        .arg("--config")
        .arg(&p)
        .args(["config", "set", "PORT", "3200"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    assert!(a.wait().unwrap().success());
    assert!(b.wait().unwrap().success());
    let doc = fs::read_to_string(&p)
        .unwrap()
        .parse::<toml_edit::DocumentMut>()
        .unwrap();
    assert_eq!(doc["runtime"]["HOST"].as_str(), Some("localhost"));
    assert_eq!(doc["runtime"]["PORT"].as_integer(), Some(3200));
    assert!(doc.to_string().contains("# retained comment"));
}
#[test]
fn filesystem_failure_is_operation_error_and_secret_rejection_has_no_side_effect() {
    let f = Fixture::new();
    let file = f.0.join("not-a-directory");
    fs::write(&file, "keep").unwrap();
    let out = f
        .command()
        .arg("--config")
        .arg(file.join("config.toml"))
        .args(["config", "init"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(fs::read_to_string(file).unwrap(), "keep");
    let missing = f.0.join("not-created");
    let out = f
        .command()
        .arg("--config")
        .arg(missing.join("config.toml"))
        .args(["config", "set", "GITHUB_TOKEN", "secret-needle"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(!missing.exists());
    assert!(!String::from_utf8_lossy(&out.stderr).contains("secret-needle"));
}
#[cfg(unix)]
#[test]
fn symbolic_config_targets_are_rejected_and_permissions_preserved() {
    use std::os::unix::{fs::symlink, fs::PermissionsExt};
    let f = Fixture::new();
    let target = f.0.join("actual.toml");
    fs::write(&target, "schema_version = 1\n[runtime]\n").unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
    let link = f.0.join("alias.toml");
    symlink(&target, &link).unwrap();
    let out = f
        .command()
        .arg("--config")
        .arg(link)
        .args(["config", "set", "PORT", "3200"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let out = f
        .command()
        .arg("--config")
        .arg(&target)
        .args(["config", "set", "PORT", "3200"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        fs::metadata(target).unwrap().permissions().mode() & 0o777,
        0o640
    );
}

#[cfg(unix)]
#[test]
fn native_config_filename_does_not_panic_during_json_reporting() {
    use std::os::unix::ffi::OsStringExt;
    let f = Fixture::new();
    let path =
        f.0.join(std::ffi::OsString::from_vec(b"config-\xff.toml".to_vec()));
    let out = f
        .command()
        .arg("--config")
        .arg(&path)
        .args(["config", "init", "-o", "json"])
        .output()
        .unwrap();
    // APFS rejects filenames containing invalid UTF-8 at the filesystem layer.
    // That is an operation error, not a lossy replacement or a CLI panic.
    #[cfg(target_os = "macos")]
    if !out.status.success() {
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(!path.exists());
        return;
    }
    assert!(out.status.success(), "{out:?}");
    assert!(path.is_file());
    let out = f
        .command()
        .arg("--config")
        .arg(&path)
        .args(["config", "show", "-o", "json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["scope"], "invocation");
}

#[test]
fn file_network_configuration_reports_alias_overrides_and_relative_ca() {
    let f = Fixture::new();
    let path = f.0.join("network.toml");
    fs::write(&path, "schema_version=1\n[runtime]\nHTTP_PROXY='http://file-user:file-secret@127.0.0.1:7000'\nNODE_EXTRA_CA_CERTS='roots.pem'\nPRTS_INSTANCE_NAME='test-instance'\n").unwrap();
    let output = f
        .command()
        .env("http_proxy", "http://env-user:env-secret@127.0.0.1:8000")
        .arg("--config")
        .arg(&path)
        .args(["config", "show", "-o", "json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    for secret in ["file-secret", "env-secret", "file-user", "env-user"] {
        assert!(!text.contains(secret));
    }
    let report: serde_json::Value = serde_json::from_str(&text).unwrap();
    let fields = report["fields"].as_array().unwrap();
    let proxy = fields.iter().find(|v| v["key"] == "HTTP_PROXY").unwrap();
    assert_eq!(proxy["source"], "environment");
    assert_eq!(proxy["value"], "[redacted]");
    let ca = fields
        .iter()
        .find(|v| v["key"] == "NODE_EXTRA_CA_CERTS")
        .unwrap();
    assert_eq!(ca["source"], "file");
    assert_eq!(
        ca["value"],
        f.0.join("roots.pem").to_string_lossy().as_ref()
    );
    assert!(!f.0.join("data").exists());
}

#[test]
fn validate_rejects_invalid_management_settings_from_env_and_toml_without_echo() {
    let f = Fixture::new();
    let path = f.0.join("bad.toml");
    for (key, value) in [
        ("PRTS_INSTANCE_NAME", "private name"),
        ("PRTS_CONTROL_ENDPOINT", "private.sock"),
        (
            "GITHUB_MIRRORS",
            "https://valid.example,http://mirror.example/private",
        ),
        ("GITHUB_MIRRORS", "https://user:private@mirror.example"),
        ("GITHUB_MIRRORS", "https://mirror.example/?private"),
        ("GITHUB_MIRRORS", "https://mirror.example/#private"),
        ("GITHUB_MIRRORS", "https://10.0.0.1/private"),
        ("GITHUB_MIRRORS", "https://[::1]/private"),
        ("GITHUB_MIRRORS", "https://localhost/private"),
        ("GITHUB_MIRRORS", "https://mirror..example/private"),
        ("GITHUB_MIRRORS", r"https://mirror.example/path\private"),
    ] {
        for from_env in [true, false] {
            let mut command = f.command();
            if from_env {
                command.env(key, value);
            } else {
                fs::write(
                    &path,
                    format!("schema_version=1\n[runtime]\n{key}='{value}'\n"),
                )
                .unwrap();
                command.arg("--config").arg(&path);
            }
            let output = command
                .args(["config", "validate", "-o", "json"])
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(2));
            let message = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(message.contains(key), "{message}");
            assert!(!message.contains("private") && !message.contains("mirror.example"));
        }
    }
}

#[test]
fn validate_rejects_invalid_file_mirror_even_when_environment_overrides_it() {
    let f = Fixture::new();
    let path = f.0.join("mirrors.toml");
    fs::write(
        &path,
        "schema_version=1\n[runtime]\nGITHUB_MIRRORS='http://bad.example/private'\n",
    )
    .unwrap();
    let output = f
        .command()
        .arg("--config")
        .arg(&path)
        .env("GITHUB_MIRRORS", "https://valid.example")
        .args(["config", "validate", "-o", "json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    for bytes in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(bytes);
        assert!(!text.contains("private") && !text.contains(".example"));
    }
    assert!(String::from_utf8_lossy(&output.stderr).contains("GITHUB_MIRRORS"));

    // Ordinary reads still use startup's warn-and-skip policy.
    let shown = f
        .command()
        .arg("--config")
        .arg(&path)
        .args(["config", "show", "-o", "json"])
        .output()
        .unwrap();
    assert!(shown.status.success());
    let report: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
    let mirrors = report["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|field| field["key"] == "GITHUB_MIRRORS")
        .unwrap();
    assert_eq!(mirrors["value"], serde_json::json!([]));
}

#[test]
fn show_counts_only_supported_mirrors_and_redacts_inputs() {
    let f = Fixture::new();
    let output = f
        .command()
        .env(
            "GITHUB_MIRRORS",
            " https://good.example// , http://localhost:8080, https://private@bad.example ",
        )
        .args(["config", "show", "-o", "json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let field = report["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["key"] == "GITHUB_MIRRORS")
        .unwrap();
    assert_eq!(
        field["value"],
        serde_json::json!(["[redacted]", "[redacted]"])
    );
    assert_eq!(field["input"], "[redacted]");
    for bytes in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(bytes);
        assert!(!text.contains("private") && !text.contains(".example"));
    }
}

#[test]
fn invalid_management_and_proxy_file_values_are_rejected_without_secret_echo() {
    let f = Fixture::new();
    let path = f.0.join("bad.toml");
    for entry in [
        "PRTS_INSTANCE_NAME='not a name'",
        "PRTS_CONTROL_ENDPOINT='relative.sock'",
        "HTTPS_PROXY='http://private-secret@[invalid'",
        "HTTP_PROXY='http://user:private-secret space@127.0.0.1:8080'",
        "HTTP_PROXY='http://127.0.0.1:99999'",
        "HTTP_PROXY='http://127.0.0.1:not-a-port'",
    ] {
        fs::write(&path, format!("schema_version=1\n[runtime]\n{entry}\n")).unwrap();
        let output = f
            .command()
            .arg("--config")
            .arg(&path)
            .args(["config", "validate"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("private-secret"));
    }
}

#[test]
fn wiki_image_limit_configuration() {
    let f = Fixture::new();
    let path = f.0.join("images.toml");
    fs::write(
        &path,
        "schema_version=1\n[runtime]\nPRTS_MAX_IMAGE_BYTES=2097152\n",
    )
    .unwrap();
    for (file, env, expected) in [
        (false, None, 8388608),
        (true, None, 2097152),
        (true, Some("4194304"), 4194304),
    ] {
        let mut cmd = f.command();
        if file {
            cmd.arg("--config").arg(&path);
        }
        if let Some(value) = env {
            cmd.env("PRTS_MAX_IMAGE_BYTES", value);
        }
        let out = cmd.args(["-o", "json", "config", "show"]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let field = report["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["key"] == "PRTS_MAX_IMAGE_BYTES")
            .unwrap();
        assert_eq!(field["value"], expected);
    }
    for value in ["", "0", "-1", "1.5", "8M", "18446744073709551616"] {
        let out = f
            .command()
            .env("PRTS_MAX_IMAGE_BYTES", value)
            .args(["config", "validate"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{value}: {out:?}");
    }
    for value in ["0", "-1", "1.5", "'8M'"] {
        fs::write(
            &path,
            format!("schema_version=1\n[runtime]\nPRTS_MAX_IMAGE_BYTES={value}\n"),
        )
        .unwrap();
        let out = f
            .command()
            .arg("--config")
            .arg(&path)
            .args(["config", "validate"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{value}: {out:?}");
    }
}

#[test]
fn data_source_pubkey_validation_config_show_set_and_default_source_rejection() {
    use base64::Engine as _;
    use ring::signature::KeyPair as _;

    let rng = ring::rand::SystemRandom::new();
    let pkcs8 = ring::signature::Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    let keypair = ring::signature::Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
    let keynum = 0x1234_5678_9ABC_DEF0u64.to_le_bytes();
    let mut pub_blob = Vec::with_capacity(42);
    pub_blob.extend_from_slice(b"Ed");
    pub_blob.extend_from_slice(&keynum);
    pub_blob.extend_from_slice(keypair.public_key().as_ref());
    let valid_pubkey = base64::engine::general_purpose::STANDARD.encode(&pub_blob);

    let f = Fixture::new();

    // 1. Default source shows official_required with both embedded keys.
    let out = f
        .command()
        .args(["config", "show", "-o", "json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        report["derived"]["release_signature"]["mode"],
        "official_required"
    );
    assert_eq!(report["derived"]["release_signature"]["enforced"], true);
    assert_eq!(
        report["derived"]["release_signature"]["key_ids"],
        serde_json::json!(["7C905642A49B87FC", "877ADD77570E638F"])
    );

    // 2. Default source + PRTS_DATA_SOURCE_PUBKEY is rejected by validate, show, and prts-mcp startup.
    for args in [["config", "validate"], ["config", "show"]] {
        let out = f
            .command()
            .env("PRTS_DATA_SOURCE_PUBKEY", &valid_pubkey)
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
    }
    let server_out = Command::new(env!("CARGO_BIN_EXE_prts-mcp"))
        .env_clear()
        .env("HOME", &f.0)
        .env("PRTS_TRANSPORT", "stdio")
        .env("PRTS_DATA_SOURCE_PUBKEY", &valid_pubkey)
        .output()
        .unwrap();
    assert_eq!(server_out.status.code(), Some(2), "{server_out:?}");

    // 3. `config set PRTS_DATA_SOURCE_PUBKEY` without custom repo is rejected and preserves file.
    let path = f.0.join("signing.toml");
    let initial = "schema_version = 1\n[runtime]\n";
    fs::write(&path, initial).unwrap();
    let out = f
        .command()
        .arg("--config")
        .arg(&path)
        .args(["config", "set", "PRTS_DATA_SOURCE_PUBKEY", &valid_pubkey])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert_eq!(fs::read_to_string(&path).unwrap(), initial);

    // 4. Custom source without pubkey shows neutral custom_disabled status.
    let out = f
        .command()
        .arg("--config")
        .arg(&path)
        .args(["config", "set", "PRTS_DATA_SOURCE_REPO", "team/assets"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let out = f
        .command()
        .arg("--config")
        .arg(&path)
        .args(["config", "show", "-o", "json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        report["derived"]["release_signature"]["mode"],
        "custom_disabled"
    );
    assert_eq!(report["derived"]["release_signature"]["enforced"], false);

    // 5. Invalid pubkey format is rejected on custom source.
    let out = f
        .command()
        .arg("--config")
        .arg(&path)
        .args([
            "config",
            "set",
            "PRTS_DATA_SOURCE_PUBKEY",
            "not-a-valid-key",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");

    // 6. Valid pubkey on custom source succeeds and reports custom_required + keyId.
    let out = f
        .command()
        .arg("--config")
        .arg(&path)
        .args(["config", "set", "PRTS_DATA_SOURCE_PUBKEY", &valid_pubkey])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let out = f
        .command()
        .arg("--config")
        .arg(&path)
        .args(["config", "validate"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let out = f
        .command()
        .arg("--config")
        .arg(&path)
        .args(["config", "show", "-o", "json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        report["derived"]["release_signature"]["mode"],
        "custom_required"
    );
    assert_eq!(report["derived"]["release_signature"]["enforced"], true);
    assert_eq!(
        report["derived"]["release_signature"]["key_ids"],
        serde_json::json!(["123456789ABCDEF0"])
    );
}
