//! PRTS Wiki API client — port of TS `api/prtsWiki.ts` request half.
//!
//! Contract: application-shared 1.5 s rate limiter whose slot is reserved BEFORE any
//! await (concurrent callers get distinct slots), 15 s per-request timeout,
//! `PRTS API error: HTTP <status>` for non-2xx, JSON bodies. Proxy and CA
//! behavior comes from the immutable application configuration. Legacy
//! constructors capture environment and platform proxy discovery once.

use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::{header, Method, Request, Response, StatusCode, Url};
use serde_json::Value;

pub const PRTS_API_ENDPOINT: &str = "https://prts.wiki/api.php";
pub const USER_AGENT: &str = "PRTS-MCP-Bot/0.1 (Arknights fan-creation helper)";
pub const RATE_LIMIT_INTERVAL_MS: i64 = 1500;
pub const REQUEST_TIMEOUT_MS: u64 = 15_000;
const MAX_API_BYTES: usize = 32 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
const ALLOWED_API_HOSTS: [&str; 1] = ["prts.wiki"];

/// The slot reservation from TS `rateLimit()`: each caller immediately takes
/// `max(now, next_allowed)` and bumps the cursor, THEN sleeps until its slot.
/// Sharing one limiter across transports would let a test fake bypass the
/// production throttle, so each transport owns its limiter instance.
pub struct RateLimiter {
    next_allowed_ms: Mutex<i64>,
    interval_ms: i64,
}

impl RateLimiter {
    pub fn new(interval_ms: i64) -> Self {
        Self {
            next_allowed_ms: Mutex::new(0),
            interval_ms,
        }
    }

    /// Reserve the next slot; returns how long to sleep before firing.
    pub fn reserve(&self, now_ms: i64) -> i64 {
        let mut next = self.next_allowed_ms.lock().expect("rate limiter lock");
        let slot = now_ms.max(*next);
        *next = slot + self.interval_ms;
        slot - now_ms
    }
}

/// Errors surface as bare message strings — the tool layer prefixes them
/// (`搜索 PRTS 失败：…`); wording parity is pinned by the differential
/// corpus (bun 1.3.14 phrasing for network failures and JSON rejects).
#[async_trait]
pub trait WikiTransport: Send + Sync {
    async fn get(&self, params: &[(String, String)]) -> Result<Value, String>;
    async fn post(&self, params: &[(String, String)]) -> Result<Value, String>;
    /// `downloadImageSafe` raw path: same rate limiter, UA, redirect-follow,
    /// 30 s timeout; all boundary checks (host/MIME/cap/magic) run inside —
    /// the message strings are the pinned oracle wordings.
    async fn download_image(&self, url: &str) -> Result<Vec<u8>, String>;
}

pub struct ReqwestWikiTransport {
    client: reqwest::Client,
    limiter: RateLimiter,
    max_image_bytes: usize,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl Default for ReqwestWikiTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl ReqwestWikiTransport {
    pub fn new() -> Self {
        Self::with_network(&crate::config::network::NetworkConfig::from_env())
    }
    pub fn with_network(network: &crate::config::network::NetworkConfig) -> Self {
        Self::with_image_limit(network, crate::config::DEFAULT_MAX_IMAGE_BYTES)
    }

    /// Construct the application client with its startup image byte limit.
    pub fn with_image_limit(
        network: &crate::config::network::NetworkConfig,
        max_image_bytes: usize,
    ) -> Self {
        Self {
            client: Self::client_builder(network)
                .build()
                .expect("reqwest client builds"),
            limiter: RateLimiter::new(RATE_LIMIT_INTERVAL_MS),
            max_image_bytes,
        }
    }

    fn client_builder(network: &crate::config::network::NetworkConfig) -> reqwest::ClientBuilder {
        let mut builder = network
            .client_builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_millis(REQUEST_TIMEOUT_MS))
            .read_timeout(Duration::from_millis(IMAGE_TIMEOUT_MS));
        // Bun honors NODE_EXTRA_CA_CERTS; the replay differential relies on
        // the same env here, and production deployments behind TLS
        // interception get corporate roots for free.
        if let Some(path) = &network.extra_ca {
            if let Ok(pem) = std::fs::read(path) {
                if let Ok(cert) = reqwest::Certificate::from_pem(&pem) {
                    builder = builder.add_root_certificate(cert);
                }
            }
        }
        builder
    }

    async fn sleep_until_slot(&self) {
        let wait = self.limiter.reserve(now_ms());
        if wait > 0 {
            tokio::time::sleep(Duration::from_millis(wait as u64)).await;
        }
    }

    async fn request(&self, method: Method, params: &[(String, String)]) -> Result<Value, String> {
        self.sleep_until_slot().await;
        let request = match method {
            Method::POST => self.client.post(PRTS_API_ENDPOINT).form(params),
            _ => self.client.get(PRTS_API_ENDPOINT).query(params),
        };
        let bytes = with_deadline(REQUEST_TIMEOUT_MS, async {
            let response = self
                .send_with_redirects(request, &ALLOWED_API_HOSTS)
                .await?;
            if !response.status().is_success() {
                return Err(format!(
                    "PRTS API error: HTTP {}",
                    response.status().as_u16()
                ));
            }
            read_bounded_body(response, MAX_API_BYTES, "PRTS API response").await
        })
        .await?;
        serde_json::from_slice::<Value>(&bytes).map_err(|_| INVALID_JSON_MESSAGE.to_string())
    }

    /// The initial URL is the fixed endpoint or a validated image URL. Only
    /// buffered form bodies are replayed, and only for 307/308 redirects.
    async fn send_with_redirects(
        &self,
        builder: reqwest::RequestBuilder,
        allowed_hosts: &[&str],
    ) -> Result<Response, String> {
        let mut request = builder
            .header(header::USER_AGENT, USER_AGENT)
            .build()
            .map_err(|e| map_network_error(&e))?;
        let mut hops = 0;
        loop {
            let next = request.try_clone().ok_or("cannot replay request body")?;
            let response = self
                .client
                .execute(next)
                .await
                .map_err(|e| map_network_error(&e))?;
            if !apply_redirect(&mut request, &response, allowed_hosts, hops)? {
                return Ok(response);
            }
            hops += 1;
        }
    }
}

fn allowed_url(raw: &str, url: &Url, hosts: &[&str]) -> bool {
    // The URL parser can repair missing slashes and strip empty userinfo.
    let Some((scheme, rest)) = raw.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    scheme.eq_ignore_ascii_case("https")
        && !authority.is_empty()
        && !authority.contains('@')
        && !authority.ends_with(':')
        && !raw.contains(['\\', ' '])
        && !raw.bytes().any(|b| b.is_ascii_control())
        && url.scheme() == "https"
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
        && url.host_str().is_some_and(|host| hosts.contains(&host))
}

fn apply_redirect(
    request: &mut Request,
    response: &Response,
    allowed_hosts: &[&str],
    hops: usize,
) -> Result<bool, String> {
    let switch_to_get = match response.status() {
        StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND | StatusCode::SEE_OTHER => true,
        StatusCode::TEMPORARY_REDIRECT | StatusCode::PERMANENT_REDIRECT => false,
        _ => return Ok(false),
    };
    if hops >= MAX_REDIRECTS {
        return Err("too many redirects".into());
    }
    let mut locations = response.headers().get_all(header::LOCATION).iter();
    let location = locations
        .next()
        .and_then(|value| value.to_str().ok())
        .ok_or("invalid redirect URL")?;
    if locations.next().is_some() {
        return Err("invalid redirect URL".into());
    }
    let url = Url::parse(location).map_err(|_| "invalid redirect URL")?;
    if !allowed_url(location, &url, allowed_hosts) {
        return Err("redirected to disallowed URL".into());
    }
    *request.url_mut() = url;
    if switch_to_get && request.method() == Method::POST {
        *request.method_mut() = Method::GET;
        *request.body_mut() = None;
        request.headers_mut().remove(header::CONTENT_TYPE);
        request.headers_mut().remove(header::CONTENT_LENGTH);
    }
    Ok(true)
}

async fn with_deadline(
    timeout_ms: u64,
    transfer: impl std::future::Future<Output = Result<Vec<u8>, String>>,
) -> Result<Vec<u8>, String> {
    tokio::time::timeout(Duration::from_millis(timeout_ms), transfer)
        .await
        .map_err(|_| TIMEOUT_MESSAGE.to_string())?
}

/// Count decoded chunks regardless of Content-Length or compression.
async fn read_bounded_body(
    mut response: Response,
    limit: usize,
    label: &str,
) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| map_network_error(&e))? {
        if chunk.len() > limit.saturating_sub(body.len()) {
            return Err(format!("{label} exceeds {limit} byte cap"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Bun 1.3.14 `fetch` rejection phrasing — pinned by corpus goldens
/// (runtime-specific wording, same category as the QuickJS regex detail).
const TIMEOUT_MESSAGE: &str = "The operation timed out.";
const INVALID_JSON_MESSAGE: &str = "Failed to parse JSON";

/// `downloadImageSafe` boundary set (prtsWiki.ts): HTTPS only, the single
/// allowed image host checked before each hop, MIME allow-list,
/// and the configured cap counted on the decoded HTTP response body bytes.
const ALLOWED_IMAGE_HOSTS: [&str; 1] = ["media.prts.wiki"];
const ALLOWED_IMAGE_MIMES: [&str; 3] = ["image/png", "image/jpeg", "image/webp"];
const IMAGE_TIMEOUT_MS: u64 = 30_000;

/// `imageMagicOk`: PNG/JPEG/WebP signature bytes.
pub fn image_magic_ok(data: &[u8], mime: &str) -> bool {
    match mime {
        "image/png" => data.starts_with(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
        "image/jpeg" => data.len() >= 3 && data[..3] == [0xff, 0xd8, 0xff],
        "image/webp" => data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP",
        _ => false,
    }
}

/// Map reqwest failures onto the oracle runtime's phrasing (bun 1.3.14
/// collapses its fetch rejection to this message regardless of the
/// underlying socket cause; verified against the dead-proxy golden).
fn map_network_error(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        return TIMEOUT_MESSAGE.to_string();
    }
    "Unable to connect. Is the computer able to access the url?".to_string()
}

impl ReqwestWikiTransport {
    /// `downloadImageSafe` — full boundary chain with the pinned messages.
    pub async fn download_image_safe(&self, url: &str) -> Result<Vec<u8>, String> {
        let parsed = Url::parse(url).map_err(|_| {
            let authority = url.split('/').nth(2).unwrap_or("");
            let host = authority.rsplit('@').next().unwrap_or("");
            format!("image URL host not allowed: {host}")
        })?;
        if !allowed_url(url, &parsed, &ALLOWED_IMAGE_HOSTS) {
            let host = parsed.host_str().unwrap_or("");
            return Err(format!("image URL host not allowed: {host}"));
        }
        self.sleep_until_slot().await;
        with_deadline(IMAGE_TIMEOUT_MS, async {
            let response = self
                .send_with_redirects(self.client.get(parsed), &ALLOWED_IMAGE_HOSTS)
                .await?;
            if !response.status().is_success() {
                return Err(format!("image fetch HTTP {}", response.status().as_u16()));
            }
            let ctype = response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_lowercase();
            if !ALLOWED_IMAGE_MIMES.contains(&ctype.as_str()) {
                return Err(format!("bad content-type: {}\"", ctype));
            }
            self.read_image_body(response, &ctype).await
        })
        .await
    }

    async fn read_image_body(&self, response: Response, ctype: &str) -> Result<Vec<u8>, String> {
        let body = read_bounded_body(response, self.max_image_bytes, "image").await?;
        if !image_magic_ok(&body, ctype) {
            return Err(format!("magic bytes mismatch for \"{ctype}\""));
        }
        Ok(body)
    }
}

#[async_trait]
impl WikiTransport for ReqwestWikiTransport {
    async fn get(&self, params: &[(String, String)]) -> Result<Value, String> {
        self.request(Method::GET, params).await
    }

    async fn post(&self, params: &[(String, String)]) -> Result<Value, String> {
        self.request(Method::POST, params).await
    }

    async fn download_image(&self, url: &str) -> Result<Vec<u8>, String> {
        self.download_image_safe(url).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn redirect(status: u16, location: &str) -> Response {
        axum::http::Response::builder()
            .status(status)
            .header(header::LOCATION, location)
            .body("")
            .unwrap()
            .into()
    }

    #[test]
    fn redirect_targets_are_checked_before_changing_the_request() {
        let endpoint = Url::parse(PRTS_API_ENDPOINT).unwrap();
        let mut request = Request::new(Method::GET, endpoint.clone());
        for target in [
            "/api.php",
            "//prts.wiki/api.php",
            "https:prts.wiki",
            "not a url",
            "http://prts.wiki/",
            "https://prts.wiki.example/",
            "https://media.prts.wiki/",
            "https://user@prts.wiki/",
            "https://:pass@prts.wiki/",
            "https://@prts.wiki/",
            "https://prts.wiki:/",
            "https://prts.wiki:8443/",
        ] {
            assert!(
                apply_redirect(&mut request, &redirect(302, target), &ALLOWED_API_HOSTS, 0)
                    .is_err(),
                "{target}"
            );
            assert_eq!(request.url(), &endpoint);
        }
        let mut ambiguous = redirect(302, PRTS_API_ENDPOINT);
        ambiguous
            .headers_mut()
            .append(header::LOCATION, header::HeaderValue::from_static("/other"));
        assert!(apply_redirect(&mut request, &ambiguous, &ALLOWED_API_HOSTS, 0).is_err());
        assert!(apply_redirect(
            &mut request,
            &redirect(301, PRTS_API_ENDPOINT),
            &ALLOWED_IMAGE_HOSTS,
            0
        )
        .is_err());
        let image = redirect(308, "https://media.prts.wiki:443/image.png");
        assert!(apply_redirect(&mut request, &image, &ALLOWED_IMAGE_HOSTS, 0).unwrap());
        assert_eq!(request.url().as_str(), "https://media.prts.wiki/image.png");
    }

    #[test]
    fn redirects_allow_five_hops_and_only_replay_post_when_required() {
        let mut request = Request::new(Method::POST, Url::parse(PRTS_API_ENDPOINT).unwrap());
        *request.body_mut() = Some("action=parse".into());
        request.headers_mut().insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        let response = redirect(307, "https://prts.wiki/next?foo=1");
        for hops in 0..5 {
            assert!(apply_redirect(&mut request, &response, &ALLOWED_API_HOSTS, hops).unwrap());
            assert_eq!(request.method(), Method::POST);
            assert_eq!(request.body().unwrap().as_bytes().unwrap(), b"action=parse");
        }
        assert_eq!(
            apply_redirect(&mut request, &response, &ALLOWED_API_HOSTS, 5).unwrap_err(),
            "too many redirects"
        );
        let see_other = redirect(303, "https://prts.wiki/result");
        assert!(apply_redirect(&mut request, &see_other, &ALLOWED_API_HOSTS, 0).unwrap());
        assert_eq!(request.method(), Method::GET);
        assert!(request.body().is_none());
        assert!(!request.headers().contains_key(header::CONTENT_TYPE));
        assert_eq!(request.url().as_str(), "https://prts.wiki/result");
    }

    #[tokio::test]
    async fn api_body_limit_accumulates_chunks() {
        let chunks =
            tokio_stream::iter([Ok::<_, std::io::Error>(vec![0; MAX_API_BYTES]), Ok(vec![1])]);
        let response = axum::http::Response::new(reqwest::Body::wrap_stream(chunks)).into();
        let err = read_bounded_body(response, MAX_API_BYTES, "PRTS API response")
            .await
            .unwrap_err();
        assert_eq!(err, "PRTS API response exceeds 33554432 byte cap");
    }

    #[tokio::test(start_paused = true)]
    async fn deadline_includes_waiting_for_body_after_headers() {
        let start = tokio::time::Instant::now();
        let result = with_deadline(REQUEST_TIMEOUT_MS, async {
            tokio::time::sleep(Duration::from_secs(10)).await;
            let stalled = tokio_stream::pending::<Result<Vec<u8>, std::io::Error>>();
            let response = axum::http::Response::new(reqwest::Body::wrap_stream(stalled)).into();
            read_bounded_body(response, MAX_API_BYTES, "PRTS API response").await
        })
        .await;
        assert_eq!(result.unwrap_err(), TIMEOUT_MESSAGE);
        assert_eq!(start.elapsed(), Duration::from_millis(REQUEST_TIMEOUT_MS));
    }

    #[tokio::test]
    async fn image_body_limit_counts_decoded_bytes_and_preserves_payload() {
        use std::io::Write;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        async fn read(size: usize, limit: usize, gzip: bool) -> Result<Vec<u8>, String> {
            let mut payload = vec![0; size];
            payload[..8].copy_from_slice(&[0x89, b'P', b'N', b'G', 13, 10, 26, 10]);
            let wire = if gzip {
                let mut encoder =
                    flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
                encoder.write_all(&payload).unwrap();
                encoder.finish().unwrap()
            } else {
                payload.clone()
            };
            let network = crate::config::network::NetworkConfig::from_lookup(|_| None);
            let transport = ReqwestWikiTransport::with_image_limit(&network, limit);
            let listener = match tokio::net::TcpListener::bind("127.0.0.1:0").await {
                Ok(listener) => listener,
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                    // With loopback disabled, feed decoded bytes through the
                    // same response reader without exercising reqwest's codec.
                    use std::io::Read;
                    eprintln!("loopback unavailable ({e}), testing decoded image in memory");
                    let decoded = if gzip {
                        let mut out = Vec::new();
                        flate2::read::GzDecoder::new(&wire[..])
                            .read_to_end(&mut out)
                            .unwrap();
                        out
                    } else {
                        wire
                    };
                    let response = axum::http::Response::new(decoded).into();
                    let bytes = transport.read_image_body(response, "image/png").await?;
                    assert_eq!(bytes, payload);
                    return Ok(bytes);
                }
                Err(e) => panic!("image listener: {e}"),
            };
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0; 4096];
                let received = socket.read(&mut request).await.unwrap();
                assert!(received > 0);
                let encoding = if gzip {
                    "Content-Encoding: gzip\r\n"
                } else {
                    ""
                };
                let headers = format!("HTTP/1.1 200 OK\r\nContent-Type: image/png\r\n{encoding}Content-Length: {}\r\nConnection: close\r\n\r\n", wire.len());
                socket.write_all(headers.as_bytes()).await.unwrap();
                let _ = socket.write_all(&wire).await;
            });
            let response = transport
                .client
                .get(format!("http://{address}/image"))
                .send()
                .await
                .unwrap();
            let result = transport.read_image_body(response, "image/png").await;
            server.await.unwrap();
            if let Ok(bytes) = &result {
                assert_eq!(bytes, &payload);
            }
            result
        }
        let default = crate::config::DEFAULT_MAX_IMAGE_BYTES;
        assert_eq!(
            read(2_286_778, default, false).await.unwrap().len(),
            2_286_778
        );
        assert_eq!(read(default, default, false).await.unwrap().len(), default);
        for gzip in [false, true] {
            assert_eq!(
                read(default + 1, default, gzip).await.unwrap_err(),
                format!("image exceeds {default} byte cap")
            );
        }
        assert_eq!(
            read(1025, 1024, false).await.unwrap_err(),
            "image exceeds 1024 byte cap"
        );
    }

    // When loopback is unavailable, observe which host the configured
    // connector attempts to resolve. No system DNS or socket is needed.
    async fn check_proxy_resolution() {
        use reqwest::dns::{Name, Resolve, Resolving};
        use std::sync::Arc;

        struct Resolver(Mutex<Vec<String>>);
        impl Resolve for Resolver {
            fn resolve(&self, name: Name) -> Resolving {
                self.0.lock().unwrap().push(name.as_str().into());
                Box::pin(async { Err("fixture resolver".into()) })
            }
        }
        let resolver = Arc::new(Resolver(Mutex::new(Vec::new())));
        let network = crate::config::network::NetworkConfig::from_lookup(|key| {
            (key == "HTTP_PROXY").then(|| "http://proxy-fixture.invalid:8080".into())
        });
        let client = ReqwestWikiTransport::client_builder(&network)
            .dns_resolver(resolver.clone())
            .build()
            .unwrap();
        assert!(client
            .get("http://wiki-fixture.invalid/api")
            .send()
            .await
            .is_err());
        assert_eq!(*resolver.0.lock().unwrap(), ["proxy-fixture.invalid"]);
    }

    #[tokio::test]
    async fn application_proxy_is_used_by_wiki_client_without_ambient_lookup() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = match tokio::net::TcpListener::bind("127.0.0.1:0").await {
            Ok(listener) => listener,
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                eprintln!("loopback unavailable ({e}), testing proxy selection via resolver");
                return check_proxy_resolution().await;
            }
            Err(e) => panic!("proxy listener: {e}"),
        };
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        let network = crate::config::network::NetworkConfig::from_lookup(|key| {
            (key == "HTTP_PROXY").then(|| proxy.clone())
        });
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = [0; 4096];
            let n = socket.read(&mut bytes).await.unwrap();
            assert!(String::from_utf8_lossy(&bytes[..n])
                .starts_with("GET http://wiki-fixture.invalid/api "));
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .await
                .unwrap();
        });
        let transport = ReqwestWikiTransport::with_network(&network);
        let response = transport
            .client
            .get("http://wiki-fixture.invalid/api")
            .timeout(std::time::Duration::from_secs(3))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        server.await.unwrap();
    }

    #[test]
    fn limiter_reserves_distinct_slots_before_waiting() {
        let limiter = RateLimiter::new(1500);
        // Three concurrent reservations at t=0 → slots 0/1500/3000.
        assert_eq!(limiter.reserve(0), 0);
        assert_eq!(limiter.reserve(0), 1500);
        assert_eq!(limiter.reserve(0), 3000);
        // Now at the cursor: the next slot is immediate, then the next one
        // is a full interval later.
        assert_eq!(limiter.reserve(4500), 0);
        assert_eq!(limiter.reserve(4500), 1500);
    }

    #[tokio::test]
    async fn concurrent_reservations_never_overlap() {
        // Real-clock check that reserved fire times keep the interval even
        // when futures race (the check-then-act race the TS comment names).
        let limiter = std::sync::Arc::new(RateLimiter::new(120));
        let mut handles = Vec::new();
        for _ in 0..6 {
            let l = limiter.clone();
            handles.push(tokio::spawn(async move {
                let start = now_ms();
                let wait = l.reserve(start);
                if wait > 0 {
                    tokio::time::sleep(Duration::from_millis(wait as u64)).await;
                }
                now_ms()
            }));
        }
        let mut times: Vec<i64> = Vec::new();
        for h in handles {
            times.push(h.await.expect("join"));
        }
        times.sort_unstable();
        for pair in times.windows(2) {
            let gap = pair[1] - pair[0];
            assert!(gap >= 100, "fired too close: {times:?}");
        }
    }
}
