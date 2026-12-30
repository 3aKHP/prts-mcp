//! Startup settings for automatic synchronization and GitHub access.
use crate::log_warn;
use reqwest::{header::HeaderValue, Url};

pub const AUTO_SYNC_DEFAULT_INTERVAL_SECONDS: u64 = 3600;
const AUTO_SYNC_MIN_INTERVAL_SECONDS: f64 = 60.0;
const AUTO_SYNC_MAX_INTERVAL_SECONDS: f64 = 7.0 * 24.0 * 60.0 * 60.0;

/// `resolveAutoSyncIntervalMs`: `/^[+-]?\d+$/`, 0 = startup only,
/// 60..604800 else warn + default 3600s.
pub fn resolve_auto_sync_interval_ms(raw: Option<&str>) -> u64 {
    let default_ms = AUTO_SYNC_DEFAULT_INTERVAL_SECONDS * 1000;
    let Some(raw) = raw else {
        return default_ms;
    };
    let normalized = raw.trim();
    let digits = normalized
        .strip_prefix('+')
        .or_else(|| normalized.strip_prefix('-'))
        .unwrap_or(normalized);
    let integer_spelling = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
    let interval: f64 = if integer_spelling {
        normalized.parse::<f64>().unwrap_or(f64::NAN)
    } else {
        f64::NAN
    };
    if interval == 0.0 {
        return 0;
    }
    if !interval.is_finite()
        || interval.fract() != 0.0
        || !(AUTO_SYNC_MIN_INTERVAL_SECONDS..=AUTO_SYNC_MAX_INTERVAL_SECONDS).contains(&interval)
    {
        log_warn(&format!(
            "Invalid PRTS_AUTO_SYNC_INTERVAL_SECONDS={}; using {AUTO_SYNC_DEFAULT_INTERVAL_SECONDS}s.",
            serde_json::to_string(raw).unwrap_or_default()
        ));
        return default_ms;
    }
    (interval as u64) * 1000
}

/// Validate once when loading configuration. Debug and header traces redact the value.
#[derive(Clone, Debug, PartialEq)]
pub struct GitHubToken(HeaderValue);

impl std::str::FromStr for GitHubToken {
    type Err = String;

    fn from_str(token: &str) -> Result<Self, Self::Err> {
        if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("GITHUB_TOKEN 不能用作 HTTP 请求头".into());
        }
        let mut value = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| "GITHUB_TOKEN 不能用作 HTTP 请求头")?;
        value.set_sensitive(true);
        Ok(Self(value))
    }
}

impl GitHubToken {
    pub(crate) fn authorization_header(&self) -> HeaderValue {
        self.0.clone()
    }
}

/// `parseMirrors`: split on commas, trim, strip ALL trailing slashes, drop
/// empty entries.
pub fn parse_mirrors(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim().trim_end_matches('/'))
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Parse raw `GITHUB_MIRRORS` entries while preserving nonempty slash-only
/// entries such as `"///"` so strict validation and redacted startup/CLI
/// warnings report them instead of silently dropping them.
pub(crate) fn parse_mirrors_strict(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let stripped = entry.trim_end_matches('/');
            if stripped.is_empty() {
                entry.to_string()
            } else {
                stripped.to_string()
            }
        })
        .collect()
}

/// Strict validation of a raw `GITHUB_MIRRORS` string before destructive
/// trailing-slash normalization: nonempty slash-only entries such as `"///"`
/// are preserved and rejected instead of silently vanishing.
pub(crate) fn validate_mirrors_raw(raw: &str) -> Result<(), String> {
    validate_mirrors(&parse_mirrors_strict(raw))
}

pub(crate) fn loopback_http(url: &Url) -> bool {
    url.scheme() == "http" && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
}

pub(crate) fn anonymous(url: &Url) -> bool {
    url.username().is_empty() && url.password().is_none()
}

fn has_explicit_http_authority(raw: &str) -> bool {
    if raw.contains('\\') {
        return false;
    }
    let Some((scheme, rest)) = raw.split_once("://") else {
        return false;
    };
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")) {
        return false;
    }
    if rest.starts_with('/') {
        return false;
    }
    let Some(authority) = rest.split(['/', '?', '#']).next() else {
        return false;
    };
    !authority.is_empty()
        && !authority.contains('@')
        && !authority
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
}

pub(crate) fn is_valid_https_domain(host: &str) -> bool {
    // Allow at most a single trailing FQDN root dot, rejecting empty hosts and empty labels.
    let host = host.strip_suffix('.').unwrap_or(host);
    !host.is_empty()
        && !host.split('.').any(str::is_empty)
        && host != "localhost"
        && !host.ends_with(".localhost")
}

fn is_supported_mirror_url(url: &Url) -> bool {
    if !anonymous(url) || url.query().is_some() || url.fragment().is_some() {
        return false;
    }
    if loopback_http(url) {
        return true;
    }
    #[cfg(test)]
    if matches!(
        (url.scheme(), url.host_str()),
        ("http", Some("fixture.invalid" | "one.invalid")) | ("https", Some("two.invalid"))
    ) {
        return true;
    }
    if url.scheme() != "https" {
        return false;
    }
    url.domain().is_some_and(is_valid_https_domain)
}

fn describe_rejected_mirror(index: usize, raw: &str) -> String {
    let authority_has_at = raw
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(raw)
        .split(['/', '\\', '?', '#'])
        .next()
        .is_some_and(|authority| authority.contains('@'));
    if authority_has_at {
        return format!(
            "Ignoring GITHUB_MIRRORS entry #{index}: credentials in mirror URL are not allowed."
        );
    }
    if raw.contains('\u{FFFD}') {
        return format!(
            "Ignoring GITHUB_MIRRORS entry #{index}: undecodable non-UTF-8 characters are not allowed."
        );
    }
    if !has_explicit_http_authority(raw) {
        return format!(
            "Ignoring GITHUB_MIRRORS entry #{index}: malformed URL (use https://<domain>[:port][/<prefix>] or loopback http://)."
        );
    }
    match Url::parse(raw) {
        Ok(url) if !anonymous(&url) => format!(
            "Ignoring GITHUB_MIRRORS entry #{index}: credentials in mirror URL are not allowed."
        ),
        Ok(url) if url.query().is_some() || url.fragment().is_some() => format!(
            "Ignoring GITHUB_MIRRORS entry #{index}: query strings and fragments are not allowed."
        ),
        Ok(_) => format!(
            "Ignoring GITHUB_MIRRORS entry #{index}: unsupported origin (use https://<domain>[:port][/<prefix>] or loopback http://)."
        ),
        Err(_) => format!(
            "Ignoring GITHUB_MIRRORS entry #{index}: malformed URL (use https://<domain>[:port][/<prefix>] or loopback http://)."
        ),
    }
}

pub(crate) fn supported_mirror(raw: &str) -> bool {
    !raw.contains('\u{FFFD}')
        && has_explicit_http_authority(raw)
        && Url::parse(raw).is_ok_and(|url| is_supported_mirror_url(&url))
}

pub(crate) fn validate_mirrors(mirrors: &[String]) -> Result<(), String> {
    if let Some(index) = mirrors.iter().position(|mirror| !supported_mirror(mirror)) {
        return Err(format!(
            "GITHUB_MIRRORS 第 {} 项不是受支持的镜像地址",
            index + 1
        ));
    }
    Ok(())
}

pub(crate) fn filter_supported_mirrors(mirrors: Vec<String>) -> (Vec<String>, Vec<String>) {
    let mut accepted = Vec::with_capacity(mirrors.len());
    let mut warnings = Vec::new();
    for (idx, mirror) in mirrors.into_iter().enumerate() {
        if supported_mirror(&mirror) {
            accepted.push(mirror);
        } else {
            warnings.push(describe_rejected_mirror(idx + 1, &mirror));
        }
    }
    (accepted, warnings)
}
