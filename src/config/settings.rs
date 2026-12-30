//! Explicit, side-effect-free TOML loading shared by management and legacy entries.
use crate::config::RuntimeConfig;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
use toml_edit::DocumentMut;

/// Preserve Windows environment lookup semantics after taking a snapshot.
/// All recognized runtime/proxy keys are ASCII; Unix names remain case-sensitive.
pub(super) fn environment_value<'a>(
    env: &'a BTreeMap<String, String>,
    key: &str,
) -> Option<&'a String> {
    env.get(key).or_else(|| {
        if cfg!(windows) {
            env.iter()
                .find_map(|(name, value)| name.eq_ignore_ascii_case(key).then_some(value))
        } else {
            None
        }
    })
}

pub(super) fn runtime_environment_value<'a>(
    env: &'a BTreeMap<String, String>,
    key: &str,
) -> Option<&'a String> {
    environment_value(env, key).or_else(|| {
        crate::config::network::PROXY_KEYS
            .contains(&key)
            .then(|| environment_value(env, &key.to_ascii_lowercase()))
            .flatten()
    })
}

pub fn default_path() -> Result<PathBuf, String> {
    if cfg!(windows) {
        let root = std::env::var_os("APPDATA")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::home_dir().map(|p| p.join("AppData/Roaming")));
        root.map(|p| p.join("prts-mcp/config.toml"))
            .ok_or("无法确定配置目录".into())
    } else {
        let root = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::home_dir().map(|p| p.join(".config")));
        root.map(|p| p.join("prts-mcp/config.toml"))
            .ok_or("无法确定配置目录".into())
    }
}
pub fn document(path: &Path, required: bool) -> Result<DocumentMut, String> {
    match std::fs::read_to_string(path) {
        Ok(s) => s.parse().map_err(|_| "配置 TOML 语法无效".into()),
        Err(e) if !required && e.kind() == std::io::ErrorKind::NotFound => {
            Ok("schema_version = 1\n[runtime]\n".parse().unwrap())
        }
        Err(e) => Err(format!("无法读取配置 {}: {e}", path.display())),
    }
}
pub fn values(doc: &DocumentMut, path: &Path) -> Result<BTreeMap<String, String>, String> {
    if doc.get("schema_version").and_then(|v| v.as_integer()) != Some(1) {
        return Err("schema_version 必须为 1".into());
    }
    if doc
        .iter()
        .any(|(k, _)| k != "schema_version" && k != "runtime")
    {
        return Err("未知配置表".into());
    }
    let mut out = BTreeMap::new();
    if let Some(item) = doc.get("runtime") {
        let table = item.as_table().ok_or("runtime 必须为表")?;
        for (key, value) in table.iter() {
            let field = super::schema::field(key)?;
            let mut value = field.read(value)?;
            if matches!(field.kind, super::schema::Kind::Path)
                && !value.is_empty()
                && Path::new(&value).is_relative()
            {
                value = path
                    .parent()
                    .unwrap_or(Path::new("."))
                    .join(value)
                    .into_os_string()
                    .into_string()
                    .map_err(|_| "配置文件相对路径不能表示为 UTF-8；请使用可表示的绝对路径")?
            }
            out.insert(key.into(), value);
        }
    }
    Ok(out)
}
/// The startup lookup context is immutable across reloads. Environment secrets
/// stay in process memory and are never serialized into management reports.
#[derive(Clone)]
pub struct Context {
    pub path: Option<PathBuf>,
    required: bool,
    env: BTreeMap<String, String>,
    overrides: BTreeMap<String, String>,
    home: Option<PathBuf>,
    bundle: Option<PathBuf>,
    profile: String,
    network: crate::config::network::NetworkConfig,
    control_endpoint: Option<PathBuf>,
    non_utf8_management_env: Vec<String>,
}
impl Context {
    #[cfg(test)]
    pub(crate) fn isolated(
        path: PathBuf,
        env: BTreeMap<String, String>,
        overrides: BTreeMap<String, String>,
    ) -> Self {
        Self {
            network: crate::config::network::NetworkConfig::from_lookup(|key| {
                env.get(key).cloned()
            }),
            control_endpoint: env
                .get("PRTS_CONTROL_ENDPOINT")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            non_utf8_management_env: Vec::new(),
            path: Some(path),
            required: true,
            env,
            overrides,
            home: None,
            bundle: None,
            profile: "prts-mcp".into(),
        }
    }
    pub fn capture(
        path: Option<PathBuf>,
        required: bool,
        overrides: BTreeMap<String, String>,
    ) -> Self {
        let mut env = BTreeMap::new();
        let mut non_utf8_management_env = Vec::new();
        for (k, v) in std::env::vars_os() {
            let Ok(k) = k.into_string() else {
                continue;
            };
            if k == "PRTS_CONTROL_ENDPOINT" {
                env.insert(k, v.to_string_lossy().into_owned());
                continue;
            }
            match crate::config::environment_string(&k, v) {
                Some(value) => {
                    env.insert(k, value);
                }
                None if is_strict_management_env_key(&k) => {
                    non_utf8_management_env.push(k);
                }
                None => {}
            }
        }
        Self {
            profile: "prts-mcp".into(),
            network: crate::config::network::NetworkConfig::from_env(),
            control_endpoint: std::env::var_os("PRTS_CONTROL_ENDPOINT")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            non_utf8_management_env,
            path,
            required,
            overrides,
            env,
            home: std::env::home_dir(),
            bundle: crate::config::resolve_bundle_root(),
        }
    }
    pub fn set_profile(&mut self, profile: &str) {
        self.profile = profile.to_owned();
    }
    fn file_values(&self) -> Result<BTreeMap<String, String>, String> {
        match &self.path {
            Some(path) => values(&document(path, self.required)?, path),
            None => Ok(BTreeMap::new()),
        }
    }

    pub fn read(&self) -> Result<Settings, String> {
        self.resolve(self.file_values()?)
    }

    pub(crate) fn has_non_utf8_mirrors_env(&self) -> bool {
        self.non_utf8_management_env
            .iter()
            .any(|k| is_mirrors_env_key(k))
    }

    /// Validate the same file snapshot we resolve, including masked mirrors.
    pub(crate) fn read_validated(&self) -> Result<Settings, String> {
        if let Some(key) = self.non_utf8_management_env.first() {
            return Err(format!("环境变量 {key} 包含无法解码的非 UTF-8 字符"));
        }
        let file = self.file_values()?;
        if let Some(raw) = file.get("GITHUB_MIRRORS") {
            super::schema::validate_file_mirrors(raw)?;
        }
        let settings = self.resolve(file)?;
        settings.config.validate_management()?;
        Ok(settings)
    }

    fn resolve(&self, file: BTreeMap<String, String>) -> Result<Settings, String> {
        let lookup = |key: &str| {
            self.overrides
                .get(key)
                .or_else(|| runtime_environment_value(&self.env, key))
                .or_else(|| file.get(key))
                .cloned()
        };
        let mut config = RuntimeConfig::try_from_lookup_with_home(lookup, self.home.as_deref())?;
        if !crate::config::network::PROXY_KEYS
            .iter()
            .any(|key| file.contains_key(*key))
        {
            config.network.retain_system_resolver(&self.network);
        }
        if let Some(endpoint) = &self.control_endpoint {
            config.control_endpoint = Some(endpoint.clone());
        }
        config.bundle_root = self.bundle.clone();
        let transport_input = lookup("PRTS_TRANSPORT");
        let requested = transport_input
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let stdio = match self.profile.as_str() {
            "prts-mcp-ts-stdio" => true,
            "prts-mcp-ghcr" => requested != "http",
            "prts-mcp" => requested == "stdio",
            _ => false,
        };
        let transport = if stdio { "stdio" } else { "http" }.to_owned();
        let report = super::report::configuration(
            &config,
            &transport,
            self.path.as_deref(),
            &self.env,
            &file,
            &self.overrides,
        );
        Ok(Settings {
            config,
            transport,
            report,
            transport_input,
            context: self.clone(),
        })
    }
}
pub struct Settings {
    pub config: RuntimeConfig,
    pub transport: String,
    pub report: Value,
    pub transport_input: Option<String>,
    pub context: Context,
}
pub fn load(
    path: Option<&Path>,
    automatic: bool,
    overrides: &BTreeMap<String, String>,
) -> Result<Settings, String> {
    load_context(path, automatic, overrides)?.read()
}

pub(crate) fn load_context(
    path: Option<&Path>,
    automatic: bool,
    overrides: &BTreeMap<String, String>,
) -> Result<Context, String> {
    let explicit = path.is_some();
    let path = if let Some(path) = path {
        Some(path.to_path_buf())
    } else if automatic {
        Some(default_path()?)
    } else {
        None
    };
    // File-relative paths keep the startup directory even if process code
    // subsequently changes its working directory.
    let path = path
        .map(|path| {
            if path.is_absolute() {
                Ok(path)
            } else {
                std::env::current_dir()
                    .map(|cwd| cwd.join(path))
                    .map_err(|e| e.to_string())
            }
        })
        .transpose()?;
    Ok(Context::capture(path, explicit, overrides.clone()))
}

fn env_key_matches(actual: &str, canonical: &str) -> bool {
    if cfg!(windows) {
        actual.eq_ignore_ascii_case(canonical)
    } else {
        actual == canonical
    }
}

fn is_mirrors_env_key(key: &str) -> bool {
    env_key_matches(key, "GITHUB_MIRRORS")
}

fn is_strict_management_env_key(key: &str) -> bool {
    is_mirrors_env_key(key) || env_key_matches(key, "PRTS_INSTANCE_NAME")
}
