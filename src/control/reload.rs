//! Validate a complete file candidate, then atomically publish allowed fields.
use crate::{
    config::{settings::Context, RuntimeConfig},
    sync::{jobs::Coordinator, transport::ReqwestTransport},
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

const ALLOWED: &[&str] = &[
    "PRTS_AUTO_SYNC_INTERVAL_SECONDS",
    "GITHUB_TOKEN",
    "GITHUB_MIRRORS",
];
struct Applied {
    report: Value,
    config: Arc<RuntimeConfig>,
    revision: u64,
}

pub struct Configuration {
    context: Context,
    transport: &'static str,
    jobs: Arc<Coordinator>,
    applied: Mutex<Applied>,
}
impl Configuration {
    pub fn new(
        context: Context,
        report: Value,
        transport: &'static str,
        config: Arc<RuntimeConfig>,
        jobs: Arc<Coordinator>,
    ) -> Self {
        Self {
            context,
            transport,
            jobs,
            applied: Mutex::new(Applied {
                report,
                config,
                revision: 1,
            }),
        }
    }
    pub fn show(&self) -> Value {
        let applied = self.applied.lock().expect("runtime configuration");
        let mut report = applied.report.clone();
        report["revision"] = json!(applied.revision);
        report
    }
    /// Holding this lock across candidate parsing serializes diff/reload/show.
    /// Workers take their snapshots at admission under the coordinator lock.
    pub fn evaluate(&self, expected: Option<u64>) -> Result<Value, String> {
        let mut applied = self.applied.lock().expect("runtime configuration");
        if expected.is_some_and(|revision| revision != applied.revision) {
            return Err("配置 revision 已变化，请重新 diff".into());
        }
        let mut candidate = self.context.read_validated()?;
        candidate.config.bundle_root = applied.config.bundle_root.clone();
        let mut changes = Vec::new();
        let before = applied.report["fields"]
            .as_array()
            .ok_or("配置快照缺少 fields")?;
        let after = candidate.report["fields"]
            .as_array()
            .ok_or("候选配置缺少 fields")?;
        for (old, new) in before.iter().zip(after) {
            let key = old["key"].as_str().ok_or("配置字段缺少 key")?;
            let changed = match key {
                "GITHUB_TOKEN" => applied.config.github_token != candidate.config.github_token,
                "GITHUB_MIRRORS" => {
                    applied.config.github_mirrors != candidate.config.github_mirrors
                }
                "PRTS_DEBUG_TOKEN" => applied.config.debug_token != candidate.config.debug_token,
                "HTTP_PROXY" | "HTTPS_PROXY" | "ALL_PROXY" | "NO_PROXY" => {
                    applied.config.network.values.get(key)
                        != candidate.config.network.values.get(key)
                }
                _ => old["value"] != new["value"],
            };
            if changed {
                changes.push(json!({"key":key,"before":old["value"],"after":new["value"],"action":if ALLOWED.contains(&key){"reload"}else{"restart"}}));
            }
        }
        // Compare the actual typed configuration too: redacted values and
        // derived flags (e.g. explicit SQLite disabling fallback) matter.
        let mut immutable = candidate.config.clone();
        immutable.auto_sync_interval_ms = applied.config.auto_sync_interval_ms;
        immutable.github_token = applied.config.github_token.clone();
        immutable.github_mirrors = applied.config.github_mirrors.clone();
        // HTTP port spellings that bind the same port are equivalent.
        if crate::config::ts_bind_port(
            immutable
                .port_raw
                .as_deref()
                .map(crate::config::js_parse_number)
                .unwrap_or(3000.0),
        ) == crate::config::ts_bind_port(
            applied
                .config
                .port_raw
                .as_deref()
                .map(crate::config::js_parse_number)
                .unwrap_or(3000.0),
        ) {
            immutable.port_raw = applied.config.port_raw.clone();
        }
        let restart = immutable != *applied.config || candidate.transport != self.transport;
        if restart && !changes.iter().any(|v| v["action"] == "restart") {
            changes.push(json!({"key":"derived_configuration","action":"restart"}));
        }
        if expected.is_some() && restart {
            return Err(
                "候选配置包含需要重启的变更；整批未应用，请先运行 runtime config diff".into(),
            );
        }
        let mut report = json!({"schema_version":1,"revision":applied.revision,"restart_required":restart,"changes":changes,"applied":false});
        if expected.is_some() {
            let transport = ReqwestTransport::with_network(
                candidate.config.github_mirrors.clone(),
                candidate.config.github_token.clone(),
                &candidate.config.network,
            )?;
            let config = Arc::new(candidate.config);
            let revision =
                self.jobs
                    .replace(applied.revision, config.clone(), Arc::new(transport))?;
            candidate.report["scope"] = json!("runtime");
            *applied = Applied {
                report: candidate.report,
                config,
                revision,
            };
            report["revision"] = json!(revision);
            report["applied"] = json!(true);
        }
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeMap, path::PathBuf};
    struct Fixture {
        path: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            Self {
                path: std::env::temp_dir()
                    .join(format!("prts-reload-{}.toml", uuid::Uuid::new_v4())),
            }
        }
        fn write(&self, fields: &str) {
            std::fs::write(&self.path, format!("schema_version=1\n[runtime]\n{fields}")).unwrap();
        }
        fn load(
            &self,
            env: BTreeMap<String, String>,
            args: BTreeMap<String, String>,
        ) -> (Configuration, Arc<Coordinator>) {
            let settings = Context::isolated(self.path.clone(), env, args)
                .read()
                .unwrap();
            let config = Arc::new(settings.config);
            let jobs = Coordinator::new(
                config.clone(),
                Arc::new(ReqwestTransport::new(
                    config.github_mirrors.clone(),
                    config.github_token.clone(),
                )),
            );
            (
                Configuration::new(
                    settings.context,
                    settings.report,
                    "http",
                    config,
                    jobs.clone(),
                ),
                jobs,
            )
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
    #[tokio::test]
    async fn unsupported_mirrors_reject_diff_and_reload_without_disclosure() {
        let fixture = Fixture::new();
        fixture.write("GITHUB_MIRRORS='https://mirror.example'\n");
        let (configuration, jobs) = fixture.load(BTreeMap::new(), BTreeMap::new());
        let initial = jobs.snapshot();
        for mirror in [
            "http://mirror.example/private",
            "https://user:private@mirror.example",
            "https://mirror.example/?private",
            "https://mirror.example/#private",
            "https://127.0.0.1/private",
            "https://[::1]/private",
            "https://localhost/private",
            "https://mirror..example/private",
            r"https://mirror.example/prefix\private",
        ] {
            fixture.write(&format!(
                "GITHUB_MIRRORS='https://mirror.example,{mirror}'\n"
            ));
            for revision in [None, Some(1)] {
                let error = configuration.evaluate(revision).unwrap_err();
                assert!(error.contains("GITHUB_MIRRORS"));
                assert!(!error.contains("private") && !error.contains("mirror.example"));
                assert_eq!(configuration.show()["revision"], 1);
                assert!(Arc::ptr_eq(&initial.transport, &jobs.snapshot().transport));
            }
        }
    }

    #[tokio::test]
    async fn masked_invalid_file_mirror_blocks_diff_and_reload() {
        let fixture = Fixture::new();
        fixture.write("");
        let env = BTreeMap::from([("GITHUB_MIRRORS".into(), "https://valid.example".into())]);
        let (configuration, jobs) = fixture.load(env, BTreeMap::new());
        fixture.write(
            "GITHUB_MIRRORS='http://bad.example/private'\nPRTS_AUTO_SYNC_INTERVAL_SECONDS=120\n",
        );
        for expected in [None, Some(1)] {
            let error = configuration.evaluate(expected).unwrap_err();
            assert!(error.contains("GITHUB_MIRRORS"));
            assert!(!error.contains("bad.example") && !error.contains("private"));
            assert_eq!(jobs.snapshot().revision, 1);
        }
    }

    #[tokio::test]
    async fn reload_is_atomic_revision_checked_and_redacted() {
        let fixture = Fixture::new();
        fixture.write("GITHUB_TOKEN='old-secret'\nPRTS_AUTO_SYNC_INTERVAL_SECONDS=60\n");
        let (configuration, jobs) = fixture.load(BTreeMap::new(), BTreeMap::new());
        let active = jobs.snapshot();
        fixture.write("GITHUB_TOKEN='new-secret'\nPRTS_AUTO_SYNC_INTERVAL_SECONDS=120\n");
        let diff = configuration.evaluate(None).unwrap();
        assert_eq!(diff["restart_required"], false);
        assert!(!diff.to_string().contains("secret"));
        assert_eq!(configuration.evaluate(Some(1)).unwrap()["revision"], 2);
        assert_eq!(
            jobs.snapshot().config.github_token,
            Some("new-secret".parse().unwrap())
        );
        assert_eq!(
            active.config.github_token,
            Some("old-secret".parse().unwrap())
        );
        assert!(!Arc::ptr_eq(&active.transport, &jobs.snapshot().transport));
        assert!(configuration.evaluate(Some(1)).is_err());
        fixture.write("GITHUB_TOKEN='third-secret'\nPORT=1234\n");
        assert_eq!(
            configuration.evaluate(None).unwrap()["restart_required"],
            true
        );
        assert!(configuration.evaluate(Some(2)).is_err());
        assert_eq!(
            jobs.snapshot().config.github_token,
            Some("new-secret".parse().unwrap())
        );
        assert_eq!(configuration.show()["revision"], 2);
        fixture.write("GITHUB_TOKEN='third-secret'\nGITHUB_MIRRORS='not a url'\n");
        assert!(configuration.evaluate(Some(2)).is_err());
        assert_eq!(jobs.snapshot().revision, 2);
        fixture.write("GITHUB_TOKEN='invalid secret'\n");
        let err = configuration.evaluate(Some(2)).unwrap_err();
        assert!(err.contains("GITHUB_TOKEN") && !err.contains("secret"));
        assert_eq!(jobs.snapshot().revision, 2);
        let before_removal = jobs.snapshot();
        fixture.write("GITHUB_TOKEN=''\n");
        configuration.evaluate(Some(2)).unwrap();
        assert!(jobs.snapshot().config.github_token.is_none());
        assert!(before_removal.config.github_token.is_some());
        assert!(!Arc::ptr_eq(
            &before_removal.transport,
            &jobs.snapshot().transport
        ));
    }
    #[tokio::test]
    async fn environment_arguments_and_derived_startup_policy_are_preserved() {
        let fixture = Fixture::new();
        fixture.write("GITHUB_TOKEN='file-secret'\nPRTS_AUTO_SYNC_INTERVAL_SECONDS=60\n");
        let (configuration, jobs) = fixture.load(
            BTreeMap::from([("GITHUB_TOKEN".into(), "env-secret".into())]),
            BTreeMap::from([("PRTS_AUTO_SYNC_INTERVAL_SECONDS".into(), "120".into())]),
        );
        fixture.write("GITHUB_TOKEN='changed-file-secret'\nPRTS_AUTO_SYNC_INTERVAL_SECONDS=240\n");
        assert_eq!(configuration.evaluate(None).unwrap()["changes"], json!([]));
        configuration.evaluate(Some(1)).unwrap();
        assert_eq!(
            jobs.snapshot().config.github_token,
            Some("env-secret".parse().unwrap())
        );
        assert_eq!(jobs.snapshot().config.auto_sync_interval_ms, 120000);
        // Same displayed backend, different fallback and sync policy.
        fixture.write("PRTS_DATA_BACKEND='sqlite'\n");
        assert_eq!(
            configuration.evaluate(None).unwrap()["restart_required"],
            true
        );
        assert!(configuration.evaluate(Some(2)).is_err());
    }
    #[tokio::test]
    async fn changed_debug_secret_requires_restart_even_when_both_values_are_redacted() {
        let fixture = Fixture::new();
        fixture.write("PRTS_DEBUG_TOKEN='before'\n");
        let (configuration, _) = fixture.load(BTreeMap::new(), BTreeMap::new());
        fixture.write("PRTS_DEBUG_TOKEN='after'\n");
        let diff = configuration.evaluate(None).unwrap();
        assert_eq!(diff["restart_required"], true);
        assert_eq!(diff["changes"][0]["key"], "PRTS_DEBUG_TOKEN");
        assert!(configuration.evaluate(Some(1)).is_err());
    }
    #[tokio::test]
    async fn redacted_proxy_and_management_changes_require_restart_atomically() {
        let fixture = Fixture::new();
        fixture.write(
            "HTTP_PROXY='http://user:before@127.0.0.1:8080'\nPRTS_AUTO_SYNC_INTERVAL_SECONDS=60\n",
        );
        let (configuration, jobs) = fixture.load(BTreeMap::new(), BTreeMap::new());
        fixture.write("HTTP_PROXY='http://user:after@127.0.0.1:8080'\nPRTS_AUTO_SYNC_INTERVAL_SECONDS=120\nPRTS_INSTANCE_NAME='other'\n");
        let diff = configuration.evaluate(None).unwrap();
        assert_eq!(diff["restart_required"], true);
        assert!(diff["changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["key"] == "HTTP_PROXY" && v["action"] == "restart"));
        assert!(!diff.to_string().contains("user:"));
        assert!(configuration.evaluate(Some(1)).is_err());
        assert_eq!(jobs.snapshot().config.auto_sync_interval_ms, 60000);
        assert_eq!(configuration.show()["revision"], 1);
    }
    #[tokio::test]
    async fn masked_file_proxy_addition_still_requires_restart_when_discovery_changes() {
        let fixture = Fixture::new();
        fixture.write("");
        let (configuration, _) = fixture.load(
            BTreeMap::from([("HTTP_PROXY".into(), "http://127.0.0.1:8080".into())]),
            BTreeMap::new(),
        );
        fixture.write("HTTP_PROXY='http://127.0.0.1:9000'\n");
        assert_eq!(
            configuration.evaluate(None).unwrap()["restart_required"],
            true
        );
        assert!(configuration.evaluate(Some(1)).is_err());
    }

    #[tokio::test]
    async fn data_source_pubkey_change_requires_restart() {
        use base64::Engine as _;
        use ring::signature::KeyPair as _;

        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = ring::signature::Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let keypair = ring::signature::Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let mut pub_blob = Vec::with_capacity(42);
        pub_blob.extend_from_slice(b"Ed");
        pub_blob.extend_from_slice(&0x0102_0304_0506_0708u64.to_le_bytes());
        pub_blob.extend_from_slice(keypair.public_key().as_ref());
        let pubkey = base64::engine::general_purpose::STANDARD.encode(&pub_blob);

        let fixture = Fixture::new();
        fixture.write("PRTS_DATA_SOURCE_REPO='team/assets'\n");
        let (configuration, _) = fixture.load(BTreeMap::new(), BTreeMap::new());
        fixture.write(&format!(
            "PRTS_DATA_SOURCE_REPO='team/assets'\nPRTS_DATA_SOURCE_PUBKEY='{pubkey}'\n"
        ));
        let diff = configuration.evaluate(None).unwrap();
        assert_eq!(diff["restart_required"], true);
        assert!(diff["changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["key"] == "PRTS_DATA_SOURCE_PUBKEY" && v["action"] == "restart"));
        assert!(configuration.evaluate(Some(1)).is_err());
    }
}
