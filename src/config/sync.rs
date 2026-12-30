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

/// Parse `GITHUB_MIRRORS` identically to `parse_mirrors` while also recording
/// the 1-based positions of nonempty slash-only tokens (such as `"///"`) that
/// trailing-slash normalization dropped, so strict management validation and
/// redacted diagnostics report them without maintaining a second mirror list.
pub(crate) fn parse_mirrors_with_dropped(raw: &str) -> (Vec<String>, Vec<usize>) {
    let mut mirrors = Vec::new();
    let mut dropped = Vec::new();
    for (idx, entry) in raw
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .enumerate()
    {
        let stripped = entry.trim_end_matches('/');
        if stripped.is_empty() {
            dropped.push(idx + 1);
        } else {
            mirrors.push(stripped.to_string());
        }
    }
    (mirrors, dropped)
}

/// Strict validation of a raw `GITHUB_MIRRORS` string before destructive
/// trailing-slash normalization: nonempty slash-only entries such as `"///"`
/// are preserved and rejected instead of silently vanishing.
pub(crate) fn validate_mirrors_raw(raw: &str) -> Result<(), String> {
    let (mirrors, dropped) = parse_mirrors_with_dropped(raw);
    validate_mirrors_with_dropped(&mirrors, &dropped)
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
    if raw.contains('\0') {
        return format!(
            "Ignoring GITHUB_MIRRORS entry #{index}: malformed URL (use https://<domain>[:port][/<prefix>] or loopback http://)."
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
    !raw.contains('\0')
        && has_explicit_http_authority(raw)
        && Url::parse(raw).is_ok_and(|url| is_supported_mirror_url(&url))
}

pub(crate) fn validate_mirrors_with_dropped(
    mirrors: &[String],
    dropped_indices: &[usize],
) -> Result<(), String> {
    let mut dropped_pos = 0;
    let mut mirror_iter = mirrors.iter();
    let mut raw_idx = 1;
    loop {
        if dropped_indices.get(dropped_pos).copied() == Some(raw_idx) {
            return Err(format!(
                "GITHUB_MIRRORS 第 {raw_idx} 项不是受支持的镜像地址"
            ));
        }
        let Some(mirror) = mirror_iter.next() else {
            break;
        };
        if !supported_mirror(mirror) {
            return Err(format!(
                "GITHUB_MIRRORS 第 {raw_idx} 项不是受支持的镜像地址"
            ));
        }
        raw_idx += 1;
        while dropped_indices
            .get(dropped_pos)
            .is_some_and(|&d| d < raw_idx)
        {
            dropped_pos += 1;
        }
    }
    if let Some(&d) = dropped_indices.get(dropped_pos) {
        return Err(format!("GITHUB_MIRRORS 第 {d} 项不是受支持的镜像地址"));
    }
    Ok(())
}

pub(crate) fn filter_supported_mirrors_with_dropped(
    mirrors: Vec<String>,
    dropped_indices: &[usize],
) -> (Vec<String>, Vec<String>) {
    let mut accepted = Vec::with_capacity(mirrors.len());
    let mut warnings = Vec::new();
    let mut dropped_pos = 0;
    let mut raw_idx = 1;
    for mirror in mirrors {
        while dropped_indices.get(dropped_pos).copied() == Some(raw_idx) {
            warnings.push(describe_rejected_mirror(raw_idx, "///"));
            dropped_pos += 1;
            raw_idx += 1;
        }
        if supported_mirror(&mirror) {
            accepted.push(mirror);
        } else {
            warnings.push(describe_rejected_mirror(raw_idx, &mirror));
        }
        raw_idx += 1;
    }
    for &idx in &dropped_indices[dropped_pos..] {
        warnings.push(describe_rejected_mirror(idx, "///"));
    }
    (accepted, warnings)
}
