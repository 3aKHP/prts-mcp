//! HTTP transport for GitHub Release sync: mirrors, headers, cascading fetch.
//!
//! Only direct Release list requests can carry GitHub credentials. As before,
//! release archives stream to a temp file with an incremental SHA-256 instead
//! of buffering the whole body (TS `arrayBuffer`) before writing. The
//! candidate cascade, per-candidate timeouts, and the typed direct-404
//! semantics are the oracle contract.

mod github;
#[cfg(all(test, repo_tests))]
#[path = "../../tests/support/sync_wire.rs"]
mod wire_tests;
use crate::config::sync::{
    anonymous, filter_supported_mirrors_with_dropped, is_valid_https_domain, loopback_http,
};
pub use crate::config::sync::{parse_mirrors, GitHubToken};
use crate::config::DataSource;
use github::{ReleaseApi, ReleaseList};
use std::path::Path;
use std::time::Duration;

use crate::storage::digest::Sha256;
use async_trait::async_trait;
use reqwest::{redirect::Policy, Response, StatusCode, Url};
use serde_json::Value;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::time::{timeout_at, Instant};

const MAX_REDIRECTS: usize = 10;
const MAX_JSON_BYTES: u64 = 16 * 1024 * 1024;
const MAX_DATA_BYTES: u64 = 512 * 1024 * 1024;
// Artwork parts can approach the GitHub release asset limit.
const MAX_ASSET_BYTES: u64 = 2 * 1024 * 1024 * 1024;

pub const GITHUB_UA: &str = "PRTS-MCP-Bot/0.1 (Arknights fan-creation helper)";

/// Errors distinguishable by the state machine: a direct-404 is a typed
/// "asset confirmed absent". Direct 4xx and local I/O failures stop the
/// cascade; network and body transfer failures may use another mirror.
#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("HTTP 404")]
    AssetNotFound(String),
    #[error("HTTP {0}")]
    Http(u16),
    #[error("{0}")]
    Network(String),
    #[error("local file I/O: {0}")]
    LocalIo(#[from] std::io::Error),
    #[error("invalid JSON: {0}")]
    InvalidJson(String),
}

/// Streaming download result: byte count plus the incremental SHA-256 of the
/// body, computed while writing (no second pass over the file).
#[derive(Debug, Clone)]
pub struct DownloadStats {
    pub bytes: u64,
    pub sha256: String,
}

/// The transport surface the sync state machine depends on. Production uses
/// `ReqwestTransport`; tests inject scriptable fakes at this boundary
/// (docs/06: harness injection at construction, no global fetch mocking).
#[async_trait]
pub trait Transport: Send + Sync {
    /// Only this operation can opt into GitHub authentication. Fakes and
    /// transports without credentials use the ordinary JSON path.
    async fn fetch_releases(
        &self,
        source: &DataSource,
        page: Option<u32>,
        timeout_ms: u64,
    ) -> Result<Value, TransportError> {
        self.fetch_json(ReleaseList::new(source, page).as_str(), timeout_ms)
            .await
    }

    /// fetchCascading + `res.json()` — an ok response whose body fails to
    /// parse is `InvalidJson` (TS callers see the json() rejection).
    async fn fetch_json(&self, url: &str, timeout_ms: u64) -> Result<Value, TransportError>;

    /// fetchCascading + stream-to-file + incremental hash. The destination is
    /// written directly (the caller already chose a temp path).
    async fn download(
        &self,
        url: &str,
        dest: &Path,
        timeout_ms: u64,
    ) -> Result<DownloadStats, TransportError>;

    /// Stream a file when the caller has no expected container digest.
    async fn download_file(
        &self,
        url: &str,
        dest: &Path,
        timeout_ms: u64,
    ) -> Result<u64, TransportError> {
        self.download(url, dest, timeout_ms)
            .await
            .map(|stats| stats.bytes)
    }

    /// Stream without hashing, rejecting excess bytes before writing them.
    async fn download_file_limited(
        &self,
        url: &str,
        dest: &Path,
        timeout_ms: u64,
        limit: u64,
    ) -> Result<u64, TransportError>;

    /// Database downloads stop before writing bytes beyond the manifest.
    /// Fakes may use this fallback; the network implementation enforces the
    /// limit before each write.
    async fn download_limited(
        &self,
        url: &str,
        dest: &Path,
        timeout_ms: u64,
        limit: u64,
    ) -> Result<DownloadStats, TransportError> {
        let stats = self.download(url, dest, timeout_ms).await?;
        if stats.bytes > limit {
            return Err(TransportError::Network(
                "download exceeds declared length".into(),
            ));
        }
        Ok(stats)
    }

    /// `parseMirrors()` at construction time — the blind-download fallback
    /// only exists when mirrors are configured.
    fn mirrors(&self) -> Vec<String>;
}

#[derive(Clone, Copy)]
enum Target<'a> {
    ReleaseList(&'a ReleaseList),
    Public(&'a Url),
}

impl<'a> Target<'a> {
    fn url(self) -> &'a str {
        match self {
            Self::ReleaseList(list) => list.as_str(),
            Self::Public(url) => url.as_str(),
        }
    }
}

/// Release metadata and redirects may select only HTTPS download origins.
/// Match configured mirrors by origin (including port), never by suffix.
pub(super) fn trusted_asset(url: &Url, mirrors: &[String]) -> bool {
    if url.scheme() != "https" || !anonymous(url) {
        return false;
    }
    // domain() also excludes IP literals, including mapped IPv6 addresses.
    let Some(host) = url.domain() else {
        return false;
    };
    if !is_valid_https_domain(host) {
        return false;
    }
    let host = host.strip_suffix('.').unwrap_or(host);
    (url.port().is_none()
        && matches!(
            host,
            "github.com" | "objects.githubusercontent.com" | "release-assets.githubusercontent.com"
        ))
        || mirrors.iter().any(|base| {
            Url::parse(base)
                .is_ok_and(|mirror| anonymous(&mirror) && mirror.origin() == url.origin())
        })
}

fn redirect_target(response: &Response, mirrors: &[String]) -> Result<Url, TransportError> {
    response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|location| response.url().join(location).ok())
        .filter(|next| trusted_asset(next, mirrors))
        .ok_or_else(|| TransportError::Network("invalid release asset redirect".into()))
}

fn timed_out(_: tokio::time::error::Elapsed) -> TransportError {
    TransportError::Network("sync request timeout".into())
}

/// The same deadline covers the response and its destination. A stalled
/// destination cannot be fixed by requesting the body from another mirror.
async fn local_io_until(
    deadline: Instant,
    operation: impl std::future::Future<Output = std::io::Result<()>>,
) -> Result<(), TransportError> {
    timeout_at(deadline, operation).await.map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::TimedOut, "download file I/O timeout")
    })??;
    Ok(())
}

struct Transfer {
    response: Response,
    deadline: Instant,
}

impl Transfer {
    fn check_length(&self, limit: u64) -> Result<(), TransportError> {
        if self.response.content_length().is_some_and(|n| n > limit) {
            return Err(TransportError::Network(
                "download exceeds declared length".into(),
            ));
        }
        Ok(())
    }

    /// Reuse the candidate's original deadline across all body chunks.
    async fn write_to(
        mut self,
        mut output: impl AsyncWrite + Unpin,
        limit: u64,
        mut hasher: Option<Sha256>,
    ) -> Result<(u64, Option<String>), TransportError> {
        let mut bytes = 0_u64;
        while let Some(chunk) = timeout_at(self.deadline, self.response.chunk())
            .await
            .map_err(timed_out)?
            .map_err(|e| TransportError::Network(e.without_url().to_string()))?
        {
            bytes = bytes
                .checked_add(chunk.len() as u64)
                .filter(|n| *n <= limit)
                .ok_or_else(|| {
                    TransportError::Network("download exceeds declared length".into())
                })?;
            local_io_until(self.deadline, output.write_all(&chunk)).await?;
            if let Some(hash) = &mut hasher {
                hash.update(&chunk);
            }
        }
        local_io_until(self.deadline, output.flush()).await?;
        Ok((bytes, hasher.map(Sha256::finish)))
    }

    async fn write_buffered(
        self,
        file: &mut (impl AsyncWrite + Unpin),
        limit: u64,
        compute_hash: bool,
    ) -> Result<(u64, Option<String>), TransportError> {
        let deadline = self.deadline;
        let writer = tokio::io::BufWriter::new(&mut *file);
        let result = self
            .write_to(writer, limit, compute_hash.then(Sha256::new))
            .await;
        if matches!(result, Err(TransportError::Network(_))) {
            // Dropping BufWriter discards unsent bytes, but Tokio may already
            // have queued a file write. Surface its error before retrying.
            local_io_until(deadline, file.flush()).await?;
        }
        result
    }

    async fn write_file(
        self,
        dest: &Path,
        limit: u64,
        compute_hash: bool,
    ) -> Result<(u64, Option<String>), TransportError> {
        struct PartGuard(Option<std::path::PathBuf>);
        impl Drop for PartGuard {
            fn drop(&mut self) {
                if let Some(path) = self.0.take() {
                    let _ = std::fs::remove_file(path);
                }
            }
        }

        self.check_length(limit)?;
        let part = dest.with_file_name(format!(
            ".{}.{}.part",
            dest.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("download"),
            uuid::Uuid::new_v4().simple()
        ));
        let file = std::fs::File::create_new(&part)?;
        let mut guard = PartGuard(Some(part.clone()));
        let mut file = tokio::fs::File::from_std(file);
        let deadline = self.deadline;
        let result = self.write_buffered(&mut file, limit, compute_hash).await;
        if result.is_ok() {
            local_io_until(deadline, file.sync_all()).await?;
        }
        drop(file);
        // Before retrying a body failure, surface any local cleanup failure.
        // Drop still covers cancellation and failed sync/rename.
        if result.is_err() {
            std::fs::remove_file(&part)?;
        } else {
            std::fs::rename(&part, dest)?;
        }
        guard.0 = None;
        result
    }
}

pub struct ReqwestTransport {
    client: reqwest::Client,
    mirrors: Vec<String>,
    api: ReleaseApi,
}

impl ReqwestTransport {
    /// Compatibility constructor for callers without an application snapshot.
    pub fn new(mirrors: Vec<String>, token: Option<GitHubToken>) -> Self {
        Self::try_new(mirrors, token).expect("reqwest client builds")
    }
    pub fn try_new(mirrors: Vec<String>, token: Option<GitHubToken>) -> Result<Self, String> {
        Self::with_network(
            mirrors,
            token,
            &crate::config::network::NetworkConfig::from_env(),
        )
    }
    pub fn with_network(
        mirrors: Vec<String>,
        token: Option<GitHubToken>,
        network: &crate::config::network::NetworkConfig,
    ) -> Result<Self, String> {
        Self::with_network_and_dropped(mirrors, &[], token, network)
    }

    pub(crate) fn with_network_and_dropped(
        mirrors: Vec<String>,
        dropped_indices: &[usize],
        token: Option<GitHubToken>,
        network: &crate::config::network::NetworkConfig,
    ) -> Result<Self, String> {
        let builder = network.client_builder().redirect(Policy::none());
        // Unit tests also exercise plain HTTP through a local authenticated
        // proxy with reserved .invalid names. The URL checks below still apply.
        #[cfg(not(test))]
        let builder = builder.https_only(true);
        let client = builder
            .user_agent(GITHUB_UA)
            .build()
            .map_err(|_| "无法构建同步 HTTP 客户端")?;
        let api = ReleaseApi::new(network.client_builder(), token)?;
        let (mirrors, warnings) = filter_supported_mirrors_with_dropped(mirrors, dropped_indices);
        for warning in warnings {
            crate::log_warn(&warning);
        }
        Ok(Self {
            client,
            mirrors,
            api,
        })
    }

    // Validate before entering the cascade. A rejected URL must never be
    // embedded verbatim in a mirror request, even after a direct failure.
    fn public_url(&self, raw: &str) -> Result<Url, TransportError> {
        let invalid = || TransportError::Network("invalid release URL".into());
        let url = Url::parse(raw).map_err(|_| invalid())?;
        if !anonymous(&url) {
            return Err(invalid());
        }
        let api = url.scheme() == "https"
            && url.host_str() == Some("api.github.com")
            && url.port().is_none();
        #[cfg(test)]
        let fixture = matches!(
            (url.scheme(), url.host_str()),
            ("http", Some("fixture.invalid" | "one.invalid")) | ("https", Some("two.invalid"))
        );
        #[cfg(not(test))]
        let fixture = false;
        if !loopback_http(&url) && !api && !fixture && !trusted_asset(&url, &self.mirrors) {
            return Err(invalid());
        }
        Ok(url)
    }

    async fn public_get(&self, mut url: Url) -> Result<Response, TransportError> {
        for hop in 0..=MAX_REDIRECTS {
            // Only direct local fixtures/mirrors may use plain HTTP.
            let request = if hop == 0 && loopback_http(&url) {
                reqwest::Client::builder()
                    .no_proxy()
                    .redirect(Policy::none())
                    .user_agent(GITHUB_UA)
                    .build()
                    .map_err(|_| TransportError::Network("cannot build loopback client".into()))?
                    .get(url)
            } else {
                self.client.get(url)
            };
            let response = request
                .send()
                .await
                .map_err(|e| TransportError::Network(e.without_url().to_string()))?;
            if !matches!(
                response.status(),
                StatusCode::MOVED_PERMANENTLY
                    | StatusCode::FOUND
                    | StatusCode::SEE_OTHER
                    | StatusCode::TEMPORARY_REDIRECT
                    | StatusCode::PERMANENT_REDIRECT
            ) {
                return Ok(response);
            }
            url = redirect_target(&response, &self.mirrors)?;
        }
        Err(TransportError::Network(
            "too many release asset redirects".into(),
        ))
    }

    /// Each mirror starts with a fresh timeout and an anonymous request.
    async fn attempt(
        &self,
        target: Target<'_>,
        timeout_ms: u64,
    ) -> Result<Transfer, TransportError> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(1));
        let response = timeout_at(deadline, async {
            match target {
                Target::ReleaseList(list) => self.api.get(list).await,
                Target::Public(url) => self.public_get(url.clone()).await,
            }
        })
        .await
        .map_err(timed_out)??;
        Ok(Transfer { response, deadline })
    }

    async fn json(&self, target: Target<'_>, timeout_ms: u64) -> Result<Value, TransportError> {
        let read_bytes = |transfer: Transfer| async move {
            transfer.check_length(MAX_JSON_BYTES)?;
            let mut bytes = Vec::new();
            transfer.write_to(&mut bytes, MAX_JSON_BYTES, None).await?;
            Ok::<Vec<u8>, TransportError>(bytes)
        };
        let url = target.url();
        let mut last_error = match self.attempt(target, timeout_ms).await {
            Ok(transfer) => {
                let status = transfer.response.status();
                if status.is_success() {
                    match read_bytes(transfer).await {
                        Ok(bytes) => {
                            return serde_json::from_slice(&bytes)
                                .map_err(|e| TransportError::InvalidJson(e.to_string()));
                        }
                        Err(err) => err,
                    }
                } else if status == StatusCode::NOT_FOUND {
                    return Err(TransportError::AssetNotFound(url.to_owned()));
                } else if status.is_client_error() {
                    return Err(TransportError::Http(status.as_u16()));
                } else {
                    TransportError::Http(status.as_u16())
                }
            }
            Err(err) => err,
        };
        for mirror in &self.mirrors {
            let Ok(candidate) = self.public_url(&format!("{mirror}/{url}")) else {
                continue;
            };
            match self.attempt(Target::Public(&candidate), timeout_ms).await {
                Ok(transfer) if transfer.response.status().is_success() => {
                    match read_bytes(transfer).await {
                        Ok(bytes) => {
                            return serde_json::from_slice(&bytes)
                                .map_err(|e| TransportError::InvalidJson(e.to_string()));
                        }
                        Err(err) => last_error = err,
                    }
                }
                Ok(transfer) => {
                    last_error = TransportError::Http(transfer.response.status().as_u16())
                }
                Err(err) => last_error = err,
            }
        }
        Err(last_error)
    }

    async fn stream_file(
        &self,
        url: &str,
        dest: &Path,
        timeout_ms: u64,
        limit: u64,
        compute_hash: bool,
    ) -> Result<(u64, Option<String>), TransportError> {
        self.download_with_mirrors(url, dest, limit, compute_hash, |candidate| async move {
            self.attempt(Target::Public(&candidate), timeout_ms).await
        })
        .await
    }

    async fn download_with_mirrors<
        F: std::future::Future<Output = Result<Transfer, TransportError>>,
    >(
        &self,
        url: &str,
        dest: &Path,
        limit: u64,
        compute_hash: bool,
        mut attempt: impl FnMut(Url) -> F,
    ) -> Result<(u64, Option<String>), TransportError> {
        let primary = self.public_url(url)?;
        let limit = limit.min(MAX_ASSET_BYTES);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut mirrors = self
            .mirrors
            .iter()
            .filter_map(|mirror| self.public_url(&format!("{mirror}/{primary}")).ok());
        let mut candidate = primary.clone();
        let mut direct = true;
        loop {
            let result = match attempt(candidate).await {
                Ok(transfer) => {
                    let status = transfer.response.status();
                    if status.is_success() {
                        transfer.write_file(dest, limit, compute_hash).await
                    } else if direct && status == StatusCode::NOT_FOUND {
                        return Err(TransportError::AssetNotFound(primary.to_string()));
                    } else if direct && status.is_client_error() {
                        return Err(TransportError::Http(status.as_u16()));
                    } else {
                        Err(TransportError::Http(status.as_u16()))
                    }
                }
                Err(err) => Err(err),
            };
            if !matches!(
                result,
                Err(TransportError::Network(_) | TransportError::Http(_))
            ) {
                return result;
            }
            let Some(next) = mirrors.next() else {
                return result;
            };
            candidate = next;
            direct = false;
        }
    }
}

#[async_trait]
impl Transport for ReqwestTransport {
    async fn fetch_releases(
        &self,
        source: &DataSource,
        page: Option<u32>,
        timeout_ms: u64,
    ) -> Result<Value, TransportError> {
        self.json(
            Target::ReleaseList(&ReleaseList::new(source, page)),
            timeout_ms,
        )
        .await
    }

    async fn fetch_json(&self, url: &str, timeout_ms: u64) -> Result<Value, TransportError> {
        self.json(Target::Public(&self.public_url(url)?), timeout_ms)
            .await
    }

    async fn download(
        &self,
        url: &str,
        dest: &Path,
        timeout_ms: u64,
    ) -> Result<DownloadStats, TransportError> {
        self.download_limited(url, dest, timeout_ms, MAX_DATA_BYTES)
            .await
    }

    async fn download_limited(
        &self,
        url: &str,
        dest: &Path,
        timeout_ms: u64,
        limit: u64,
    ) -> Result<DownloadStats, TransportError> {
        let (bytes, sha256) = self.stream_file(url, dest, timeout_ms, limit, true).await?;
        Ok(DownloadStats {
            bytes,
            sha256: sha256.expect("requested SHA-256"),
        })
    }

    async fn download_file(
        &self,
        url: &str,
        dest: &Path,
        timeout_ms: u64,
    ) -> Result<u64, TransportError> {
        self.stream_file(url, dest, timeout_ms, MAX_ASSET_BYTES, false)
            .await
            .map(|(bytes, _)| bytes)
    }

    async fn download_file_limited(
        &self,
        url: &str,
        dest: &Path,
        timeout_ms: u64,
        limit: u64,
    ) -> Result<u64, TransportError> {
        self.stream_file(url, dest, timeout_ms, limit, false)
            .await
            .map(|(bytes, _)| bytes)
    }

    fn mirrors(&self) -> Vec<String> {
        self.mirrors.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rejected_original_url_never_enters_the_mirror_cascade() {
        let transport = ReqwestTransport::new(vec!["http://127.0.0.1:0".into()], None);
        for url in [
            "https://user:secret@github.com/file",
            "https://unexpected.example/file",
        ] {
            let err = transport.fetch_json(url, 100).await.unwrap_err();
            assert_eq!(err.to_string(), "invalid release URL");
        }
    }

    #[test]
    fn json_length_limit_is_checked_before_buffering() {
        let response = axum::http::Response::new(vec![0_u8; MAX_JSON_BYTES as usize + 1]).into();
        let transfer = Transfer {
            response,
            deadline: Instant::now() + Duration::from_secs(1),
        };
        assert!(transfer.check_length(MAX_JSON_BYTES).is_err());
    }

    #[test]
    fn redirects_cannot_leave_trusted_https_origins() {
        use reqwest::ResponseBuilderExt;
        let redirect = |location: &str| {
            let response = axum::http::Response::builder()
                .url(Url::parse("https://github.com/release").unwrap())
                .status(302)
                .header("location", location)
                .body("")
                .unwrap()
                .into();
            redirect_target(
                &response,
                &["https://mirror.example".into(), "https://10.0.0.1".into()],
            )
        };
        for target in [
            "http://github.com/asset",
            "http://127.0.0.1/a",
            "//localhost/a",
            "https://10.0.0.1/a",
            "https://169.254.169.254/a",
            "https://[::ffff:127.0.0.1]/a",
            "//evil.example/a",
            "https://user@github.com/a",
        ] {
            assert!(redirect(target).is_err(), "{target}");
        }
        assert_eq!(
            redirect("/asset").unwrap().as_str(),
            "https://github.com/asset"
        );
        assert!(redirect("https://release-assets.githubusercontent.com/a").is_ok());
        assert!(redirect("https://mirror.example/a").is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_body_cannot_extend_the_request_deadline() {
        let stream = tokio_stream::pending::<Result<Vec<u8>, std::io::Error>>();
        let response = axum::http::Response::new(reqwest::Body::wrap_stream(stream)).into();
        let start = Instant::now();
        let transfer = Transfer {
            response,
            deadline: start + Duration::from_secs(2),
        };
        tokio::time::advance(Duration::from_secs(1)).await;
        let err = transfer
            .write_to(Vec::new(), MAX_JSON_BYTES, None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("timeout"));
        assert_eq!(start.elapsed(), Duration::from_secs(2));
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_write_and_flush_use_the_original_deadline() {
        // A one-byte pipe with no reader stalls a direct write. A larger
        // buffer accepts the entire chunk and stalls only during flush.
        for capacity in [1, 16] {
            let (writer, _reader) = tokio::io::duplex(1);
            let output = tokio::io::BufWriter::with_capacity(capacity, writer);
            let deadline = Instant::now() + Duration::from_secs(2);
            let transfer = Transfer {
                response: axum::http::Response::new("body").into(),
                deadline,
            };
            tokio::time::advance(Duration::from_secs(1)).await;
            let error =
                tokio::time::timeout(Duration::from_secs(3), transfer.write_to(output, 4, None))
                    .await
                    .expect("unbounded local I/O")
                    .unwrap_err();
            assert!(
                matches!(error, TransportError::LocalIo(err) if err.kind() == std::io::ErrorKind::TimedOut)
            );
            assert_eq!(Instant::now(), deadline);
        }
    }

    #[tokio::test]
    async fn chunks_are_bounded_even_without_content_length() {
        let stream = tokio_stream::iter([Ok::<_, std::io::Error>("abc"), Ok("def")]);
        let response = axum::http::Response::new(reqwest::Body::wrap_stream(stream)).into();
        let transfer = Transfer {
            response,
            deadline: Instant::now() + Duration::from_secs(1),
        };
        let mut output = Vec::new();
        transfer.check_length(4).unwrap();
        let err = transfer.write_to(&mut output, 4, None).await.unwrap_err();
        assert!(err.to_string().contains("exceeds"));
        assert_eq!(output, b"abc");
    }

    fn truncated_transfer(deadline: Instant) -> Transfer {
        // Bypass the outer 8 KiB buffer so the first write reaches the file.
        let stream = tokio_stream::iter([
            Ok(vec![0_u8; 16 * 1024]),
            Err(std::io::Error::other("truncated body")),
        ]);
        Transfer {
            response: axum::http::Response::new(reqwest::Body::wrap_stream(stream)).into(),
            deadline,
        }
    }

    #[tokio::test]
    async fn pending_file_error_takes_precedence_over_truncated_body() {
        let path = std::env::temp_dir().join(format!("prts-drain-{}", uuid::Uuid::new_v4()));
        std::fs::write(&path, b"").unwrap();
        // Tokio accepts the bytes before the read-only handle fails in its worker.
        let mut file = tokio::fs::File::open(&path).await.unwrap();
        let result = truncated_transfer(Instant::now() + Duration::from_secs(5))
            .write_buffered(&mut file, MAX_DATA_BYTES, true)
            .await;
        drop(file);
        std::fs::remove_file(path).unwrap();
        assert!(
            matches!(result, Err(TransportError::LocalIo(_))),
            "{result:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn pending_flush_after_truncated_body_uses_remaining_deadline() {
        let (writer, _reader) = tokio::io::duplex(1);
        let mut pending = tokio::io::BufWriter::with_capacity(32 * 1024, writer);
        let deadline = Instant::now() + Duration::from_secs(2);
        let transfer = truncated_transfer(deadline);
        tokio::time::advance(Duration::from_secs(1)).await;
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            transfer.write_buffered(&mut pending, MAX_DATA_BYTES, false),
        )
        .await
        .expect("unbounded drain");
        assert!(
            matches!(result, Err(TransportError::LocalIo(e)) if e.kind() == std::io::ErrorKind::TimedOut)
        );
        assert_eq!(Instant::now(), deadline);
    }

    #[tokio::test]
    async fn local_rename_failure_never_requests_a_mirror() {
        let transport = ReqwestTransport::new(vec!["https://mirror.example".into()], None);
        let dir = std::env::temp_dir().join(format!("prts-dest-{}", uuid::Uuid::new_v4()));
        let dest = dir.join("existing-directory");
        std::fs::create_dir_all(&dest).unwrap();
        for compute_hash in [true, false] {
            let mut requests = Vec::new();
            let result = transport
                .download_with_mirrors(
                    "https://github.com/file",
                    &dest,
                    1024,
                    compute_hash,
                    |url| {
                        requests.push(url.to_string());
                        std::future::ready(Ok(Transfer {
                            response: axum::http::Response::new("body").into(),
                            deadline: Instant::now() + Duration::from_secs(5),
                        }))
                    },
                )
                .await;
            assert!(matches!(result, Err(TransportError::LocalIo(_))));
            assert_eq!(requests, ["https://github.com/file"]);
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn body_failure_retries_but_mirror_disk_failure_stops_the_cascade() {
        let transport = ReqwestTransport::new(
            vec![
                "https://first.example".into(),
                "https://second.example".into(),
            ],
            None,
        );
        let dir = std::env::temp_dir().join(format!("prts-retry-{}", uuid::Uuid::new_v4()));
        let dest = dir.join("file");
        for fail_rename in [false, true] {
            if fail_rename {
                std::fs::create_dir(&dest).unwrap();
            }
            let mut requests = Vec::new();
            let result = transport
                .download_with_mirrors("https://github.com/file", &dest, 1024, false, |url| {
                    requests.push(url.host_str().unwrap().to_owned());
                    let response = if requests.len() == 1 {
                        let stream = tokio_stream::iter([
                            Ok("partial"),
                            Err(std::io::Error::other("broken body")),
                        ]);
                        axum::http::Response::new(reqwest::Body::wrap_stream(stream)).into()
                    } else {
                        axum::http::Response::new("good").into()
                    };
                    std::future::ready(Ok(Transfer {
                        response,
                        deadline: Instant::now() + Duration::from_secs(5),
                    }))
                })
                .await;
            assert_eq!(requests, ["github.com", "first.example"]);
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
            if fail_rename {
                assert!(matches!(result, Err(TransportError::LocalIo(_))));
            } else {
                assert_eq!(result.unwrap(), (4, None));
                assert_eq!(std::fs::read(&dest).unwrap(), b"good");
                std::fs::remove_file(&dest).unwrap();
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn stalled_direct_body_falls_back_to_configured_mirror_with_fresh_hash() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::{TcpListener, TcpStream};

        async fn read_http_head(stream: &mut TcpStream) {
            let mut req = Vec::with_capacity(512);
            let mut buf = [0_u8; 512];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") && req.len() < 8192 {
                match stream.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => req.extend_from_slice(&buf[..n]),
                }
            }
        }

        let direct = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let direct_addr = direct.local_addr().unwrap();
        let mirror = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mirror_addr = mirror.local_addr().unwrap();

        let direct_task = tokio::spawn(async move {
            if let Ok((mut stream, _)) = direct.accept().await {
                read_http_head(&mut stream).await;
                // Send >8 KiB partial body (larger than BufWriter and mirror payload) then stall.
                let partial = vec![b'X'; 16 * 1024];
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 32768\r\n\r\n")
                    .await;
                let _ = stream.write_all(&partial).await;
                let _ = stream.flush().await;
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });
        let mirror_task = tokio::spawn(async move {
            if let Ok((mut stream, _)) = mirror.accept().await {
                read_http_head(&mut stream).await;
                let body = b"mirror-ok";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.write_all(body).await;
                let _ = stream.flush().await;
                let _ = stream.shutdown().await;
            }
        });

        let transport = ReqwestTransport::new(vec![format!("http://{mirror_addr}")], None);
        let dir =
            std::env::temp_dir().join(format!("prts-sync-mirror-fallback-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("asset.bin");
        let stats = transport
            .download_limited(
                &format!("http://{direct_addr}/asset.bin"),
                &dest,
                500,
                65_536,
            )
            .await
            .expect("mirror must recover stalled direct body");
        assert_eq!(stats.bytes, 9);
        assert_eq!(std::fs::read(&dest).unwrap(), b"mirror-ok");
        let mut expected_hasher = Sha256::new();
        expected_hasher.update(b"mirror-ok");
        assert_eq!(stats.sha256, expected_hasher.finish());
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".part"))
            .collect();
        assert!(leftovers.is_empty(), "leftover part files: {leftovers:?}");
        direct_task.abort();
        let _ = mirror_task.await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn sync_client_uses_explicit_authenticated_proxy() {
        authenticated_proxy("user:password", "user:password").await;
        authenticated_proxy("user:literal%2541", "user:literal%41").await;
        authenticated_proxy("user%25:pa%25ss%3Aword", "user%:pa%ss:word").await;
    }
    async fn authenticated_proxy(encoded: &str, expected: &str) {
        use base64::Engine;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = format!("http://{encoded}@{}", listener.local_addr().unwrap());
        let expected = format!(
            "proxy-authorization: Basic {}",
            base64::engine::general_purpose::STANDARD.encode(expected)
        )
        .to_ascii_lowercase();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = vec![0; 4096];
            let n = socket.read(&mut bytes).await.unwrap();
            let request = String::from_utf8_lossy(&bytes[..n]).to_ascii_lowercase();
            assert!(request.starts_with("get http://fixture.invalid/data "));
            assert!(request.contains(&expected));
            assert!(!request.contains("fixture-token"));
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .await
                .unwrap();
        });
        let cfg = crate::config::network::NetworkConfig::from_lookup(|key| {
            (key == "HTTP_PROXY").then(|| proxy.clone())
        });
        let client =
            ReqwestTransport::with_network(vec![], Some("fixture-token".parse().unwrap()), &cfg)
                .unwrap();
        client
            .fetch_json("http://fixture.invalid/data", 3000)
            .await
            .unwrap();
        server.await.unwrap();
    }

    #[test]
    fn parse_mirrors_matches_the_oracle_rules() {
        assert!(parse_mirrors("").is_empty());
        assert!(parse_mirrors("   ").is_empty());
        assert_eq!(
            parse_mirrors("https://ghproxy.net/"),
            vec!["https://ghproxy.net"]
        );
        assert_eq!(
            parse_mirrors("https://ghproxy.net//"),
            vec!["https://ghproxy.net"]
        );
        assert_eq!(
            parse_mirrors(" https://a.example , https://b.example "),
            vec!["https://a.example", "https://b.example"]
        );
        assert_eq!(
            parse_mirrors(" https://a.example/ , https://b.example// "),
            vec!["https://a.example", "https://b.example"]
        );
        assert_eq!(
            parse_mirrors("https://a,,https://b"),
            vec!["https://a", "https://b"]
        );
        assert_eq!(
            parse_mirrors("https://a,///,https://b"),
            vec!["https://a", "https://b"]
        );
    }

    #[test]
    fn filter_supported_mirrors_warns_without_leaking_credentials_or_paths() {
        let raw_env = [
            "https://ghproxy.net",
            "https://mirror.example:8443/prefix",
            "https://fqdn.example./prefix",
            "http://127.0.0.1:8080",
            "http://localhost:8080",
            "http://[::1]:8080",
            "http://insecure.example/secret-path?key=1",
            "https://10.0.0.1:8443/internal",
            "https://localhost/local",
            "https://user:supersecret@mirror.example/p",
            "Sample-Token:sample-password@mirror.example/private",
            "http:///private-path/file?key=synthetic",
            "http://\\private-backslash/file",
            "https://mirror.example/prefix\\sub",
            "https://test-account:1234\\part@mirror.example/prefix",
            "http://test-account:1234,part@mirror.example/prefix",
            "http://test-account:1234/part@mirror.example/prefix",
            "https://.",
            "https://..",
            "https://mirror.example..",
            "https://mirror..example",
            "https://mirror.example/prefix#secret-frag",
            "https://mirror.example/prefix?key=synthetic",
            "https:mirror.example",
            "not-a-valid-url-secret-token",
        ]
        .join(",");
        let (accepted, warnings) =
            filter_supported_mirrors_with_dropped(parse_mirrors(&raw_env), &[]);
        assert_eq!(
            accepted,
            vec![
                "https://ghproxy.net",
                "https://mirror.example:8443/prefix",
                "https://fqdn.example./prefix",
                "http://127.0.0.1:8080",
                "http://localhost:8080",
                "http://[::1]:8080",
            ]
        );
        // One entry contains a comma so parse_mirrors splits it into two rejected entries.
        assert_eq!(warnings.len(), 20);
        for warning in &warnings {
            for sensitive in [
                "insecure.example",
                "10.0.0.1",
                "8443",
                "mirror.example",
                "supersecret",
                "secret-path",
                "secret-token",
                "key=1",
                "sample-token",
                "Sample-Token",
                "sample-password",
                "private-path",
                "private-backslash",
                "test-account",
                "1234",
                "synthetic",
                "secret-frag",
            ] {
                assert!(!warning.contains(sensitive), "{warning}");
            }
        }
        assert!(
            warnings[0].contains("entry #7") && warnings[0].contains("query strings and fragments")
        );
        assert!(warnings[1].contains("entry #8") && warnings[1].contains("unsupported origin"));
        assert!(warnings[2].contains("entry #9") && warnings[2].contains("unsupported origin"));
        assert!(warnings[3].contains("entry #10") && warnings[3].contains("credentials"));
        assert!(warnings[4].contains("entry #11") && warnings[4].contains("credentials"));
        assert!(warnings[5].contains("entry #12") && warnings[5].contains("malformed URL"));
        assert!(warnings[6].contains("entry #13") && warnings[6].contains("malformed URL"));
        assert!(warnings[7].contains("entry #14") && warnings[7].contains("malformed URL"));
        assert!(warnings[8].contains("entry #15") && warnings[8].contains("malformed URL"));
        assert!(warnings[9].contains("entry #16") && warnings[9].contains("unsupported origin"));
        assert!(warnings[10].contains("entry #17") && warnings[10].contains("credentials"));
        assert!(warnings[11].contains("entry #18") && warnings[11].contains("unsupported origin"));
        assert!(warnings[12].contains("entry #19") && warnings[12].contains("unsupported origin"));
        assert!(warnings[13].contains("entry #20") && warnings[13].contains("unsupported origin"));
        assert!(warnings[14].contains("entry #21") && warnings[14].contains("unsupported origin"));
        assert!(warnings[15].contains("entry #22") && warnings[15].contains("unsupported origin"));
        assert!(
            warnings[16].contains("entry #23")
                && warnings[16].contains("query strings and fragments")
        );
        assert!(
            warnings[17].contains("entry #24")
                && warnings[17].contains("query strings and fragments")
        );
        assert!(warnings[18].contains("entry #25") && warnings[18].contains("malformed URL"));
        assert!(warnings[19].contains("entry #26") && warnings[19].contains("malformed URL"));

        let transport = ReqwestTransport::new(
            vec![
                "https://ghproxy.net".into(),
                "http://insecure.example".into(),
                "https://10.0.0.1".into(),
                "https://.".into(),
                "https://mirror..example".into(),
                "https://user:pass@mirror.example".into(),
                "https://mirror.example/prefix\\sub".into(),
                "https://test-account:1234\\part@mirror.example/prefix".into(),
                "https://mirror.example/prefix#frag".into(),
                "https://mirror.example/prefix?q=1".into(),
                "https:mirror.example".into(),
            ],
            None,
        );
        assert_eq!(transport.mirrors(), vec!["https://ghproxy.net"]);
    }
}
