//! HTTP transport: Express-parity routing on `/mcp` + `/health`.
//!
//! Wire contract comes from contracts/wire/ (session lifecycle, era
//! boundary, transport edges, channel captures); every status code and body
//! shape below cites that evidence.

use std::convert::Infallible;
use std::io::{self, Write};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::Router;
use serde_json::{json, Map, Value};
use tokio_stream::{wrappers::WatchStream, StreamExt};

use crate::diagnostics::RuntimeMetrics;
use crate::protocol::dispatch::{self, ConnectionState, StatusHint, WireOutcome};
use crate::protocol::jsonrpc;
use crate::protocol::session::SessionTable;
use crate::tools::output::{parse_channel_with, OutputChannel};
use crate::tools::{AppHandle, ToolEntry};

const MAX_JSONRPC_BATCH_LEN: usize = 64;
const MAX_BATCH_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

pub struct Shared {
    pub app: AppHandle,
    pub tools: Arc<Vec<ToolEntry>>,
    pub sessions: Arc<SessionTable>,
    pub env_channel: OutputChannel,
    pub metrics: Option<Arc<RuntimeMetrics>>,
    pub debug_token: Option<String>,
}

impl Shared {
    /// `debugAuthorized`: exact `Bearer <token>` compare, length check
    /// first, then constant-time over equal lengths. No token configured →
    /// always denied (debug endpoints stay 404).
    fn debug_authorized(&self, headers: &HeaderMap) -> bool {
        let Some(expected) = &self.debug_token else {
            return false;
        };
        let Some(authorization) = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
        else {
            return false;
        };
        let expected = format!("Bearer {expected}");
        let (a, b) = (authorization.as_bytes(), expected.as_bytes());
        if a.len() != b.len() {
            return false;
        }
        let mut diff = 0u8;
        for (x, y) in a.iter().zip(b.iter()) {
            diff |= x ^ y;
        }
        diff == 0
    }
}

fn json_response(status: StatusCode, value: Value) -> Response {
    let mut response = axum::Json(value).into_response();
    *response.status_mut() = status;
    response
}

fn transport_error(status: StatusCode, code: i64, message: &str, id: Value) -> Response {
    json_response(status, jsonrpc::error(id, code, message, None))
}

fn not_initialized() -> Response {
    transport_error(
        StatusCode::BAD_REQUEST,
        -32000,
        "Bad Request: Server not initialized",
        Value::Null,
    )
}

fn session_lost(id: Value) -> Response {
    transport_error(
        StatusCode::NOT_FOUND,
        -32002,
        "MCP session lost (server may have restarted for data sync). Please ask the user to disconnect and reconnect the MCP server in the client settings — typically by toggling the MCP connection off and on, or restarting the client application.",
        id,
    )
}

fn batch_error(message: &str) -> Response {
    transport_error(StatusCode::BAD_REQUEST, -32600, message, Value::Null)
}

fn batch_response_too_large() -> Response {
    batch_error("Invalid Request: batch response exceeds size limit")
}

/// Serialize as we dispatch, retaining only the wire bytes and one live result.
/// The byte budget includes JSON separators and SSE framing.
struct ResponseBuffer {
    bytes: Vec<u8>,
    limit: usize,
    json_count: usize,
}

impl Write for ResponseBuffer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() > self.limit - self.bytes.len() {
            return Err(io::Error::other("batch response exceeds size limit"));
        }
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl ResponseBuffer {
    fn new(batch: bool) -> Self {
        Self {
            bytes: Vec::new(),
            json_count: 0,
            limit: if batch {
                MAX_BATCH_RESPONSE_BYTES
            } else {
                usize::MAX
            },
        }
    }

    fn push_json(&mut self, message: &Value) -> io::Result<()> {
        if !self.bytes.is_empty() {
            self.write_all(b",")?;
        }
        serde_json::to_writer(&mut *self, message)?;
        self.json_count += 1;
        Ok(())
    }

    fn push_sse(&mut self, message: &Value) -> io::Result<()> {
        self.write_all(b"event: message\ndata: ")?;
        serde_json::to_writer(&mut *self, message)?;
        self.write_all(b"\n\n")
    }

    fn into_json(mut self, status: StatusCode) -> Response {
        // The modern wire contract unwraps a single response, even for batches.
        if self.json_count == 0 {
            return StatusCode::ACCEPTED.into_response();
        }
        if self.json_count > 1 {
            if self.limit - self.bytes.len() < 2 {
                return batch_response_too_large();
            }
            self.bytes.insert(0, b'[');
            self.bytes.push(b']');
        }
        (
            status,
            [(header::CONTENT_TYPE, "application/json")],
            self.bytes,
        )
            .into_response()
    }

    fn into_sse(self, session_id: &str) -> Response {
        if self.bytes.is_empty() {
            return StatusCode::ACCEPTED.into_response();
        }
        let mut response =
            ([(header::CONTENT_TYPE, "text/event-stream")], self.bytes).into_response();
        if let Ok(value) = header::HeaderValue::from_str(session_id) {
            response.headers_mut().insert("mcp-session-id", value);
        }
        response
    }
}

fn accept_allows_event_stream(accept: Option<&str>) -> bool {
    accept.is_some_and(|a| {
        a.split(',')
            .any(|p| p.trim().starts_with("text/event-stream"))
    })
}

fn accept_allows_json(accept: Option<&str>) -> bool {
    accept.is_some_and(|a| {
        a.split(',')
            .any(|p| p.trim().starts_with("application/json"))
    })
}

fn content_type_is_json(content_type: Option<&str>) -> bool {
    content_type.is_some_and(|ct| {
        ct.split(';')
            .next()
            .is_some_and(|media| media.trim() == "application/json")
    })
}

/// resolveOutputChannel: query value (first string) > header > env; invalid
/// values warn (oracle wording) and fall back to content.
fn resolve_channel(
    query: &std::collections::HashMap<String, String>,
    headers: &HeaderMap,
    env_channel: OutputChannel,
) -> OutputChannel {
    let mut warn = |message: &str| crate::log_warn(message);
    if let Some(value) = query.get("output_channel") {
        return parse_channel_with(Some(value), "output_channel", &mut warn);
    }
    if let Some(value) = headers
        .get("x-prts-output-channel")
        .and_then(|v| v.to_str().ok())
    {
        return parse_channel_with(Some(value), "x-prts-output-channel", &mut warn);
    }
    env_channel
}

fn messages_of(body: &Value) -> &[Value] {
    match body {
        Value::Array(items) => items,
        other => std::slice::from_ref(other),
    }
}

const MAX_HTTP_BODY_BYTES: usize = 2 * 1024 * 1024;
const BATCH_TOO_LARGE_MARKER: &str = "__prts_batch_too_large__";

enum ParsedBody {
    Valid(Value),
    BatchTooLarge,
}

fn parse_bounded_json_body(bytes: &[u8]) -> Result<ParsedBody, serde_json::Error> {
    struct BoundedTopLevel;

    impl<'de> serde::de::DeserializeSeed<'de> for BoundedTopLevel {
        type Value = Value;

        fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            struct TopLevelVisitor;

            impl<'de> serde::de::Visitor<'de> for TopLevelVisitor {
                type Value = Value;

                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("a JSON value or bounded JSON-RPC batch array")
                }

                fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
                    Ok(Value::Bool(v))
                }

                fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
                    Ok(Value::Number(v.into()))
                }

                fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
                    Ok(Value::Number(v.into()))
                }

                fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Value, E> {
                    Ok(serde_json::Number::from_f64(v)
                        .map(Value::Number)
                        .unwrap_or(Value::Null))
                }

                fn visit_str<E>(self, v: &str) -> Result<Value, E> {
                    Ok(Value::String(v.to_owned()))
                }

                fn visit_string<E>(self, v: String) -> Result<Value, E> {
                    Ok(Value::String(v))
                }

                fn visit_none<E>(self) -> Result<Value, E> {
                    Ok(Value::Null)
                }

                fn visit_unit<E>(self) -> Result<Value, E> {
                    Ok(Value::Null)
                }

                fn visit_seq<A>(self, mut seq: A) -> Result<Value, A::Error>
                where
                    A: serde::de::SeqAccess<'de>,
                {
                    struct RejectExtra;

                    impl<'de> serde::de::DeserializeSeed<'de> for RejectExtra {
                        type Value = ();

                        fn deserialize<D>(self, _deserializer: D) -> Result<(), D::Error>
                        where
                            D: serde::Deserializer<'de>,
                        {
                            Err(serde::de::Error::custom(BATCH_TOO_LARGE_MARKER))
                        }
                    }

                    let mut items =
                        Vec::with_capacity(seq.size_hint().unwrap_or(0).min(MAX_JSONRPC_BATCH_LEN));
                    while items.len() < MAX_JSONRPC_BATCH_LEN {
                        let Some(item) = seq.next_element::<Value>()? else {
                            return Ok(Value::Array(items));
                        };
                        items.push(item);
                    }
                    let _ = seq.next_element_seed(RejectExtra)?;
                    Ok(Value::Array(items))
                }

                fn visit_map<A>(self, mut map: A) -> Result<Value, A::Error>
                where
                    A: serde::de::MapAccess<'de>,
                {
                    let mut obj = Map::new();
                    while let Some((k, v)) = map.next_entry::<String, Value>()? {
                        obj.insert(k, v);
                    }
                    Ok(Value::Object(obj))
                }
            }

            deserializer.deserialize_any(TopLevelVisitor)
        }
    }

    let mut de = serde_json::Deserializer::from_slice(bytes);
    match serde::de::DeserializeSeed::deserialize(BoundedTopLevel, &mut de) {
        Ok(value) => {
            de.end()?;
            Ok(ParsedBody::Valid(value))
        }
        Err(err) if err.to_string().contains(BATCH_TOO_LARGE_MARKER) => {
            Ok(ParsedBody::BatchTooLarge)
        }
        Err(err) => Err(err),
    }
}

/// Only a host and optional decimal port are valid here. In particular, do
/// not accept credentials, paths or URL parser normalization of malformed input.
fn authority_host_port(authority: &str) -> Option<(String, Option<u16>)> {
    let (host, port_suffix) = if let Some(rest) = authority.strip_prefix('[') {
        let (address, suffix) = rest.split_once(']')?;
        let address = address.parse::<std::net::Ipv6Addr>().ok()?;
        (address.to_string(), suffix)
    } else {
        let (name, suffix) = authority.split_at(authority.find(':').unwrap_or(authority.len()));
        let domain = name.strip_suffix('.').unwrap_or(name);
        if domain.len() > 253
            || !domain.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            })
        {
            return None;
        }
        (name.to_ascii_lowercase(), suffix)
    };
    let port = if port_suffix.is_empty() {
        None
    } else {
        let digits = port_suffix.strip_prefix(':')?;
        if !digits.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        Some(digits.parse::<u16>().ok()?)
    };
    Some((host, port))
}

fn is_loopback_host(host: &str) -> bool {
    host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

fn effective_port(scheme: &str, port: Option<u16>) -> u16 {
    port.unwrap_or(if scheme == "https" { 443 } else { 80 })
}

fn origin_allowed(headers: &HeaderMap) -> bool {
    let mut origins = headers.get_all(header::ORIGIN).iter();
    let Some(origin) = origins.next() else {
        return true;
    };
    if origins.next().is_some() {
        return false;
    }
    let Some((raw_scheme, authority)) = origin.to_str().ok().and_then(|s| s.split_once("://"))
    else {
        return false;
    };
    let origin_scheme = if raw_scheme.eq_ignore_ascii_case("http") {
        "http"
    } else if raw_scheme.eq_ignore_ascii_case("https") {
        "https"
    } else {
        return false;
    };
    let target_raw = match headers.get("x-forwarded-host") {
        Some(value) => value
            .to_str()
            .ok()
            .and_then(|s| s.split(',').next())
            .map(str::trim),
        None => headers.get(header::HOST).and_then(|v| v.to_str().ok()),
    };
    let (Some((origin_host, origin_port)), Some((target_host, target_port))) = (
        authority_host_port(authority),
        target_raw.and_then(authority_host_port),
    ) else {
        return false;
    };
    if is_loopback_host(&origin_host) && is_loopback_host(&target_host) {
        return true;
    }
    let target_scheme = match headers.get("x-forwarded-proto") {
        Some(value) => {
            let Some(proto) = value
                .to_str()
                .ok()
                .and_then(|s| s.split(',').next())
                .map(str::trim)
            else {
                return false;
            };
            if proto.eq_ignore_ascii_case("https") {
                "https"
            } else if proto.eq_ignore_ascii_case("http") {
                "http"
            } else {
                return false;
            }
        }
        None => "http",
    };
    origin_scheme == target_scheme
        && origin_host == target_host
        && effective_port(origin_scheme, origin_port) == effective_port(target_scheme, target_port)
}

pub async fn run_http(
    shared: Arc<Shared>,
    host: &str,
    bind_port: u16,
    startup_log_line: String,
    ready: Option<Arc<std::sync::atomic::AtomicBool>>,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let app = Router::new()
        .route("/mcp", any(mcp_endpoint))
        .route("/health", axum::routing::get(health))
        .route("/debug/cache", axum::routing::get(debug_cache))
        .route("/debug/metrics", axum::routing::get(debug_metrics))
        .with_state(shared);
    let listener = tokio::net::TcpListener::bind((host, bind_port)).await?;
    if let Some(ready) = ready {
        ready.store(true, std::sync::atomic::Ordering::Release);
    }
    crate::log_info(&startup_log_line);
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await
}

async fn health() -> Response {
    json_response(StatusCode::OK, json!({ "status": "ok" }))
}

/// Express `res.sendStatus(404)` parity: text/plain "Not Found".
fn not_found() -> Response {
    let mut response = Response::new(Body::from("Not Found"));
    *response.status_mut() = StatusCode::NOT_FOUND;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}

static DIAGNOSTICS_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

fn diagnostics_timeout() -> Response {
    json_response(
        StatusCode::GATEWAY_TIMEOUT,
        json!({"error": "diagnostics timed out"}),
    )
}

async fn debug_response(snapshot: impl FnOnce() -> Value + Send + 'static) -> Response {
    tokio::time::timeout(crate::tools::QUERY_TIMEOUT, async move {
        let permit = DIAGNOSTICS_SLOTS
            .acquire()
            .await
            .expect("diagnostics semaphore remains open");
        let token = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let _cancel = crate::tools::CancelOnDrop(Arc::clone(&token));
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let _scope = crate::text::cancellation::Scope::enter(token);
            if crate::text::cancellation::check().is_err() {
                return diagnostics_timeout();
            }
            json_response(StatusCode::OK, snapshot())
        })
        .await
        .unwrap_or_else(|error| {
            crate::log_err(&format!("Diagnostics worker failed: {error}"));
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        })
    })
    .await
    .unwrap_or_else(|_| diagnostics_timeout())
}

async fn debug_cache(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    if !shared.debug_authorized(&headers) {
        return not_found();
    }
    debug_response(crate::diagnostics::cache_snapshot).await
}

async fn debug_metrics(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    // TS order: metrics disabled and bad auth are indistinguishable 404s.
    let Some(metrics) = shared.metrics.clone() else {
        return not_found();
    };
    if !shared.debug_authorized(&headers) {
        return not_found();
    }
    tokio::time::timeout(crate::tools::QUERY_TIMEOUT, async move {
        let permit = DIAGNOSTICS_SLOTS
            .acquire()
            .await
            .expect("diagnostics semaphore remains open");
        let token = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let _cancel = crate::tools::CancelOnDrop(Arc::clone(&token));
        let app = shared.app.clone();
        let snap_token = Arc::clone(&token);
        let (effective_backend, has_database, permit) = match tokio::task::spawn_blocking(move || {
            let _scope = crate::text::cancellation::Scope::enter(snap_token);
            let view = app.snapshot_cancellable()?;
            let effective = view.effective_backend();
            let has_db = view.database.is_some();
            // Drop the DataView snapshot on this blocking worker rather than
            // handing an Arc<DataView> across the async join boundary.
            drop(view);
            Ok::<_, String>((effective, has_db, permit))
        })
        .await
        {
            Ok(Ok(triple)) => triple,
            Ok(Err(_)) => return diagnostics_timeout(),
            Err(error) => {
                crate::log_err(&format!("Diagnostics worker failed: {error}"));
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
        };
        // Capture live session observations, timestamp, and cumulative session
        // counters together under the session-table lock right after cold
        // backend resolution so blocking-pool queueing cannot drift them apart.
        let session_snapshot = shared.sessions.snapshot_for_metrics().await;
        let idle_timeout = shared.sessions.idle_timeout_ms();
        let app = shared.app.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let _scope = crate::text::cancellation::Scope::enter(token);
            if crate::text::cancellation::check().is_err() {
                return diagnostics_timeout();
            }
            let mut snapshot =
                metrics.snapshot_with_sessions(crate::SERVER_VERSION, idle_timeout, &session_snapshot);
            let config = app.config();
            snapshot["data_backend"] = json!({
                "preference": if config.data_backend == crate::config::DataBackend::Sqlite { "sqlite" } else { "json" },
                "effective": effective_backend,
                "fallback": config.allow_json_fallback && effective_backend == "json",
                "fallback_reason": (config.allow_json_fallback && !has_database).then_some("no_validated_database"),
            });
            json_response(StatusCode::OK, snapshot)
        })
        .await
        .unwrap_or_else(|error| {
            crate::log_err(&format!("Diagnostics worker failed: {error}"));
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        })
    })
    .await
    .unwrap_or_else(|_| diagnostics_timeout())
}

async fn mcp_endpoint(
    state: State<Arc<Shared>>,
    method: Method,
    query: Query<std::collections::HashMap<String, String>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    mcp_endpoint_with_body(state.0, method, query, headers, body).await
}

enum BodyReadError {
    TooLarge,
    Stream,
}

async fn read_bounded_body(body: Body, limit: usize) -> Result<Vec<u8>, BodyReadError> {
    let mut stream = body.into_data_stream();
    let mut buf = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| BodyReadError::Stream)?;
        if buf.len().saturating_add(chunk.len()) > limit {
            return Err(BodyReadError::TooLarge);
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

fn validate_mcp_headers(method: &Method, headers: &HeaderMap) -> Option<Response> {
    if !origin_allowed(headers) {
        return Some(transport_error(
            StatusCode::FORBIDDEN,
            -32000,
            "Forbidden: Cross-origin request rejected",
            Value::Null,
        ));
    }
    if method != Method::POST {
        return None;
    }
    if !content_type_is_json(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
    ) {
        return Some(transport_error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            -32000,
            "Unsupported Media Type: Content-Type must be application/json",
            Value::Null,
        ));
    }
    let accept = headers.get(header::ACCEPT).and_then(|v| v.to_str().ok());
    if !accept_allows_event_stream(accept) || !accept_allows_json(accept) {
        return Some(transport_error(
            StatusCode::NOT_ACCEPTABLE,
            -32000,
            "Not Acceptable: Client must accept both application/json and text/event-stream",
            Value::Null,
        ));
    }
    None
}

async fn mcp_endpoint_with_body(
    shared: Arc<Shared>,
    method: Method,
    query: Query<std::collections::HashMap<String, String>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if let Some(response) = validate_mcp_headers(&method, &headers) {
        return finish_with_metrics(&shared, &Value::Null, response);
    }
    if method != Method::POST {
        return mcp_endpoint_inner(shared, method, query, headers, || {
            Ok(ParsedBody::Valid(Value::Null))
        })
        .await;
    }
    let bytes = match read_bounded_body(body, MAX_HTTP_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(BodyReadError::TooLarge) => {
            return finish_with_metrics(
                &shared,
                &Value::Null,
                transport_error(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    -32000,
                    "Payload Too Large: Request body exceeds limit",
                    Value::Null,
                ),
            );
        }
        Err(BodyReadError::Stream) => {
            return finish_with_metrics(
                &shared,
                &Value::Null,
                transport_error(
                    StatusCode::BAD_REQUEST,
                    -32700,
                    "Parse error: Failed to read request body",
                    Value::Null,
                ),
            );
        }
    };
    mcp_endpoint_inner(shared, method, query, headers, || {
        parse_bounded_json_body(&bytes)
    })
    .await
}

fn finish_with_metrics(shared: &Shared, parsed: &Value, response: Response) -> Response {
    if let Some(metrics) = shared.metrics.as_ref() {
        let token = metrics.begin_request(parsed);
        metrics.finish_request(token, response.status().as_u16());
    }
    response
}

async fn mcp_endpoint_inner(
    shared: Arc<Shared>,
    method: Method,
    Query(query): Query<std::collections::HashMap<String, String>>,
    headers: HeaderMap,
    parse: impl FnOnce() -> serde_json::Result<ParsedBody>,
) -> Response {
    let accept = headers.get(header::ACCEPT).and_then(|v| v.to_str().ok());
    let prepared = match validate_mcp_headers(&method, &headers) {
        Some(response) => Err(response),
        None if method != Method::POST => Ok(Value::Null),
        None => {
            // D-005/D-006: unparseable bodies (including lone UTF-16 surrogates)
            // get an explicit JSON-RPC parse error; oversized batch arrays are
            // rejected before allocating past MAX_JSONRPC_BATCH_LEN.
            match parse() {
                Ok(ParsedBody::Valid(value)) => Ok(value),
                Ok(ParsedBody::BatchTooLarge) => {
                    Err(batch_error("Invalid Request: batch length exceeds limit"))
                }
                Err(err) => Err(transport_error(
                    StatusCode::BAD_REQUEST,
                    -32700,
                    &format!("Parse error: {err}"),
                    Value::Null,
                )),
            }
        }
    };

    let metrics = shared.metrics.as_ref();
    let token = metrics.map(|m| m.begin_request(prepared.as_ref().unwrap_or(&Value::Null)));
    let session = || {
        headers
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    let response = match prepared {
        Err(error) => error,
        Ok(_) if method == Method::GET => {
            handle_get(shared.clone(), accept, session(), &headers).await
        }
        Ok(_) if method == Method::DELETE => {
            handle_delete(shared.clone(), session(), &headers).await
        }
        Ok(body) if method == Method::POST => {
            handle_post(shared.clone(), body, session(), query, headers).await
        }
        Ok(_) => transport_error(
            StatusCode::METHOD_NOT_ALLOWED,
            -32000,
            "Method not allowed.",
            Value::Null,
        ),
    };
    if let (Some(metrics), Some(token)) = (metrics, token) {
        metrics.finish_request(token, response.status().as_u16());
    }
    response
}

struct OwnedModernHeaders {
    version: Option<String>,
    method: Option<String>,
    name: Option<String>,
    duplicate_name: bool,
}

impl OwnedModernHeaders {
    fn as_ref(&self) -> dispatch::ModernHeaders<'_> {
        dispatch::ModernHeaders {
            version: self.version.as_deref(),
            method: self.method.as_deref(),
            name: self.name.as_deref(),
            duplicate_name: self.duplicate_name,
        }
    }
}

/// Join repeated HTTP header fields with `", "` and trim RFC 9110 OWS
/// (`SP` / `HTAB`), matching Fetch / Node `Headers.get` semantics used by
/// the pinned SDK (UTF-8 when valid, otherwise ISO-8859-1 byte mapping).
fn joined_header(headers: &HeaderMap, name: &'static str) -> Option<String> {
    let mut values = headers.get_all(name).iter();
    let first = values.next()?;
    let decode = |v: &header::HeaderValue| match std::str::from_utf8(v.as_bytes()) {
        Ok(s) => s.to_owned(),
        Err(_) => v.as_bytes().iter().map(|&b| b as char).collect(),
    };
    let mut combined = decode(first);
    for next in values {
        combined.push_str(", ");
        combined.push_str(&decode(next));
    }
    let trimmed = combined.trim_matches([' ', '\t']);
    Some(if trimmed.len() == combined.len() {
        combined
    } else {
        trimmed.to_owned()
    })
}

fn missing_envelope_response(body: &Value, version: &str) -> Response {
    let missing = match body.pointer("/params/_meta").and_then(Value::as_object) {
        None => vec!["_meta"],
        Some(meta) => dispatch::REQUIRED_META
            .into_iter()
            .filter(|key| !meta.contains_key(*key))
            .collect(),
    };
    json_response(
        StatusCode::BAD_REQUEST,
        jsonrpc::error(
            jsonrpc::request_id(body),
            -32602,
            &format!(
                "Invalid params: the MCP-Protocol-Version header names protocol revision {version}, but the request is missing the required per-request envelope key(s): {}",
                missing.join(", ")
            ),
            Some(json!({ "envelope": { "missing": missing } })),
        ),
    )
}

/// Extract modern routing headers using Fetch/RFC 9110 comma-joining and OWS
/// trimming so ambiguous, combined, or empty headers flow through standard
/// mismatch validation and emit structured `data.mismatch` diagnostics.
/// `Mcp-Name` is decoded only when duplicated or consumed by a named method.
fn modern_routing_headers(
    headers: &HeaderMap,
    has_envelope: bool,
    method: Option<&str>,
) -> Option<OwnedModernHeaders> {
    let version = joined_header(headers, "mcp-protocol-version");
    let header_names_modern = version
        .as_deref()
        .is_some_and(|v| !v.is_empty() && v >= super::MODERN_PROTOCOL_VERSION);
    if !has_envelope && !header_names_modern {
        return None;
    }
    let duplicate_name = headers.get_all("mcp-name").iter().nth(1).is_some();
    let needs_name = duplicate_name
        || matches!(
            method,
            Some("tools/call" | "prompts/get" | "resources/read")
        );
    Some(OwnedModernHeaders {
        version,
        method: joined_header(headers, "mcp-method"),
        name: if needs_name {
            joined_header(headers, "mcp-name")
        } else {
            None
        },
        duplicate_name,
    })
}

async fn handle_post(
    shared: Arc<Shared>,
    body: Value,
    session_header: Option<String>,
    query: std::collections::HashMap<String, String>,
    headers: HeaderMap,
) -> Response {
    if let Some(items) = body.as_array() {
        if items.len() > MAX_JSONRPC_BATCH_LEN {
            return batch_error("Invalid Request: batch length exceeds limit");
        }
        if items.is_empty() {
            return batch_error("Bad Request: empty JSON-RPC batch");
        }
        // SDK 2.0.0 `classifyBatch`: inspect each element in order so an
        // earlier invalid element reports the batch-invalid error rather than
        // being shadowed by a later modern envelope claim.
        for message in items {
            if jsonrpc::has_modern_envelope(message) {
                return batch_error(
                    "Bad Request: JSON-RPC batches may not contain requests for protocol revision 2026-07-28 or later",
                );
            }
            if dispatch::validate_jsonrpc_message_union(message).is_err() {
                return batch_error("Bad Request: JSON-RPC batch contains an invalid message");
            }
        }
        // Envelope-free JSON-RPC arrays (including notification-only arrays)
        // always classify as legacy regardless of MCP-Protocol-Version headers;
        // header-only modern notification fallback applies only to single messages.
        return handle_legacy_post(shared, body, session_header, query, headers).await;
    }

    // SDK 2.0.0 `classifyInboundRequest`: valid client-sent JSON-RPC responses
    // (result or error, including ID-less error responses) always classify as
    // legacy before inspecting modern routing headers, consistent with batches.
    if dispatch::is_valid_jsonrpc_response(&body) {
        return handle_legacy_post(shared, body, session_header, query, headers).await;
    }

    // SDK 2.0.0 `classifyRequestBody`: an `initialize` request without a valid
    // modern envelope claim is a legacy handshake even when `params._meta`
    // carries a legacy/non-modern protocolVersion key. Reject modern
    // `MCP-Protocol-Version` headers with `-32020`, and otherwise route to
    // `handle_legacy_post`.
    let any_envelope = if dispatch::is_legacy_initialize_request(&body) {
        false
    } else {
        jsonrpc::has_modern_envelope(&body)
    };
    let Some(routing) = modern_routing_headers(&headers, any_envelope, jsonrpc::method_of(&body))
    else {
        return handle_legacy_post(shared, body, session_header, query, headers).await;
    };
    let routing_ref = routing.as_ref();

    let is_notification = dispatch::is_http_notification(&body);
    if let Some(version) = routing_ref
        .version
        .filter(|_| !any_envelope && !is_notification)
    {
        if let Err(error) = dispatch::validate_modern_jsonrpc_shape(&body) {
            return json_response(StatusCode::BAD_REQUEST, error);
        }
        if let Some(error) = dispatch::initialize_modern_header_mismatch(&body, Some(&routing_ref))
        {
            return json_response(StatusCode::BAD_REQUEST, error);
        }
        return missing_envelope_response(&body, version);
    }
    let channel = resolve_channel(&query, &headers, shared.env_channel);
    handle_modern(shared, &body, channel, Some(&routing_ref)).await
}

async fn handle_get(
    shared: Arc<Shared>,
    accept: Option<&str>,
    session_header: Option<String>,
    headers: &HeaderMap,
) -> Response {
    if !accept_allows_event_stream(accept) {
        return transport_error(
            StatusCode::NOT_ACCEPTABLE,
            -32000,
            "Not Acceptable: Client must accept text/event-stream",
            Value::Null,
        );
    }
    let Some(session_id) = session_header else {
        return not_initialized();
    };
    let Some(closed) = shared.sessions.subscribe(&session_id).await else {
        return session_lost(Value::Null);
    };
    if let Some(error) = validate_legacy_protocol_version(headers) {
        return error;
    }
    let mut response = idle_sse(closed);
    if let Ok(value) = header::HeaderValue::from_str(&session_id) {
        response.headers_mut().insert("mcp-session-id", value);
    }
    response
}

fn idle_sse(closed: tokio::sync::watch::Receiver<()>) -> Response {
    // There are no push events. Axum owns the timer and receiver for the
    // lifetime of this body, so a disconnect needs no background cleanup.
    let stream =
        WatchStream::from_changes(closed).map_while(|()| None::<Result<Event, Infallible>>);
    Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("keepalive"),
        )
        .into_response()
}

async fn handle_delete(
    shared: Arc<Shared>,
    session_header: Option<String>,
    headers: &HeaderMap,
) -> Response {
    let Some(session_id) = session_header else {
        return not_initialized();
    };
    if !shared.sessions.contains(&session_id).await {
        return session_lost(Value::Null);
    }
    if let Some(error) = validate_legacy_protocol_version(headers) {
        return error;
    }
    if !shared.sessions.remove(&session_id).await {
        return session_lost(Value::Null);
    }
    crate::log_info(&format!("Session {session_id} closed."));
    StatusCode::OK.into_response()
}

/// SDK 2.0.0 legacy session `validateProtocolVersion`: when an established
/// legacy session receives an `MCP-Protocol-Version` header, require a single
/// supported legacy revision (`LEGACY_PROTOCOL_VERSIONS`). Missing headers
/// default to the version negotiated at initialization.
fn validate_legacy_protocol_version(headers: &HeaderMap) -> Option<Response> {
    let mut values = headers.get_all("mcp-protocol-version").iter();
    let first = values.next()?;
    let valid = values.next().is_none()
        && first.to_str().ok().is_some_and(|raw| {
            let trimmed = raw.trim_matches([' ', '\t']);
            super::LEGACY_PROTOCOL_VERSIONS.contains(&trimmed)
        });
    if valid {
        return None;
    }
    let received = headers
        .get_all("mcp-protocol-version")
        .iter()
        .map(|h| String::from_utf8_lossy(h.as_bytes()).into_owned())
        .collect::<Vec<_>>()
        .join(", ");
    Some(transport_error(
        StatusCode::BAD_REQUEST,
        -32000,
        &format!(
            "Bad Request: Unsupported protocol version: {received} (supported versions: {})",
            super::LEGACY_PROTOCOL_VERSIONS.join(", ")
        ),
        Value::Null,
    ))
}

async fn handle_modern(
    shared: Arc<Shared>,
    body: &Value,
    channel: OutputChannel,
    headers: Option<&dispatch::ModernHeaders<'_>>,
) -> Response {
    let mut responses = ResponseBuffer::new(body.is_array());
    let mut worst = StatusHint::Ok;
    for message in messages_of(body) {
        let response = if message.is_object() {
            let dispatched = dispatch::handle_http_modern_with_headers(
                message,
                channel,
                &shared.app,
                &shared.tools,
                headers,
            )
            .await;
            let WireOutcome::Response(value) = dispatched.outcome else {
                continue;
            };
            worst = worst.max(dispatched.status_hint);
            value
        } else {
            worst = worst.max(StatusHint::BadRequest);
            jsonrpc::error(Value::Null, -32600, "Invalid Request", None)
        };
        if responses.push_json(&response).is_err() {
            return batch_response_too_large();
        }
    }
    let status = match worst {
        StatusHint::Ok => StatusCode::OK,
        StatusHint::BadRequest => StatusCode::BAD_REQUEST,
        StatusHint::NotFound => StatusCode::NOT_FOUND,
    };
    responses.into_json(status)
}

async fn handle_legacy_post(
    shared: Arc<Shared>,
    body: Value,
    session_header: Option<String>,
    query: std::collections::HashMap<String, String>,
    headers: HeaderMap,
) -> Response {
    if !body.is_array() {
        if let Err(error) = dispatch::validate_jsonrpc_message_union(&body) {
            return json_response(StatusCode::BAD_REQUEST, error);
        }
    }
    // Separate method-based stale-session recovery (matching frozen server.ts,
    // independent of ID presence) from schema-based session allocation so
    // malformed `initialize` frames receive 400/-32000 (never 404/-32002) with
    // or without a stale session ID and never allocate sessions.
    let is_init_method = jsonrpc::method_of(&body) == Some("initialize");
    let is_valid_init = dispatch::is_valid_legacy_initialize(&body);
    if let Some(session_id) = session_header {
        if let Some((state, channel)) = shared.sessions.touch(&session_id).await {
            // SDK 2.0.0 `handlePostRequest`: reject duplicate initialization
            // (single or inside a batch, including ID-less frames matching
            // `InitializeRequestSchema`) in preflight before protocol-version
            // checks or dispatching any earlier messages in the payload.
            let is_init_payload = messages_of(&body)
                .iter()
                .any(dispatch::is_legacy_initialize_payload);
            if is_init_payload {
                if state.legacy_initialized {
                    return transport_error(
                        StatusCode::BAD_REQUEST,
                        -32600,
                        "Invalid Request: Server already initialized",
                        Value::Null,
                    );
                }
                if body.as_array().is_some_and(|items| items.len() > 1) {
                    return transport_error(
                        StatusCode::BAD_REQUEST,
                        -32600,
                        "Invalid Request: Only one initialization request is allowed",
                        Value::Null,
                    );
                }
            } else if let Some(error) = validate_legacy_protocol_version(&headers) {
                return error;
            }
            return dispatch_session(&shared, &session_id, state, channel, &body).await;
        }
        // Unknown session: initialize may recover with a fresh session if schema-valid.
        if !is_init_method {
            crate::log_info(&format!("Session {session_id} not found; returning 404."));
            return session_lost(jsonrpc::request_id(&body));
        }
        if !is_valid_init {
            return not_initialized();
        }
        crate::log_info(&format!(
            "Session {session_id} not found; allowing re-initialization."
        ));
    } else if !is_valid_init {
        return not_initialized();
    }
    let channel = resolve_channel(&query, &headers, shared.env_channel);
    run_fresh_initialize(shared, &body, channel).await
}

async fn dispatch_session(
    shared: &Shared,
    session_id: &str,
    mut state: ConnectionState,
    channel: OutputChannel,
    body: &Value,
) -> Response {
    let is_batch = body.is_array();
    for message in messages_of(body) {
        if let Err(mut error) = dispatch::validate_jsonrpc_message_union(message) {
            if is_batch {
                error["id"] = Value::Null;
            }
            return json_response(StatusCode::BAD_REQUEST, error);
        }
    }
    let mut responses = ResponseBuffer::new(is_batch);
    for message in messages_of(body) {
        let response = if message.is_object() {
            let dispatched = dispatch::handle_http_legacy(
                &mut state,
                message,
                channel,
                &shared.app,
                &shared.tools,
            )
            .await;
            let WireOutcome::Response(value) = dispatched.outcome else {
                continue;
            };
            if dispatched.status_hint == StatusHint::BadRequest {
                // Double initialize: plain JSON 400, no SSE.
                return json_response(
                    StatusCode::BAD_REQUEST,
                    json!({
                        "jsonrpc": "2.0", "error": value["error"], "id": jsonrpc::request_id(message),
                    }),
                );
            }
            value
        } else {
            jsonrpc::error(Value::Null, -32600, "Invalid Request", None)
        };
        if responses.push_sse(&response).is_err() {
            return batch_response_too_large();
        }
    }
    shared.sessions.set_state(session_id, state).await;
    responses.into_sse(session_id)
}

async fn run_fresh_initialize(
    shared: Arc<Shared>,
    body: &Value,
    channel: OutputChannel,
) -> Response {
    let session_id = shared.sessions.create(channel).await;
    crate::log_info(&format!("Session {session_id} initialized."));
    let mut state = ConnectionState::default();
    let dispatched =
        dispatch::handle_http_legacy(&mut state, body, channel, &shared.app, &shared.tools).await;
    shared.sessions.set_state(&session_id, state).await;
    match dispatched.outcome {
        WireOutcome::Response(v) => {
            let mut response = ResponseBuffer::new(false);
            response
                .push_sse(&v)
                .expect("unbounded JSON value serialization");
            response.into_sse(&session_id)
        }
        WireOutcome::Accepted => StatusCode::ACCEPTED.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared() -> Arc<Shared> {
        let config = crate::config::RuntimeConfig::from_lookup(|_| None);
        Arc::new(Shared {
            app: AppHandle::from_config(&config),
            tools: Arc::new(Vec::new()),
            sessions: Arc::new(SessionTable::new(None)),
            env_channel: OutputChannel::Content,
            metrics: Some(Arc::new(RuntimeMetrics::new(["search".to_owned()]))),
            debug_token: None,
        })
    }

    fn post_headers() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
        headers.insert(
            header::ACCEPT,
            "application/json, text/event-stream".parse().unwrap(),
        );
        headers
    }

    async fn post(shared: &Arc<Shared>, headers: HeaderMap, body: &Value) -> Response {
        mcp_endpoint(
            State(shared.clone()),
            Method::POST,
            Query(Default::default()),
            headers,
            Body::from(serde_json::to_vec(body).unwrap()),
        )
        .await
    }

    async fn read_json(response: Response) -> Value {
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn debug_snapshots_run_off_worker_and_preserve_auth_and_schema() {
        let worker = std::thread::current().id();
        let response = debug_response(move || json!(std::thread::current().id() != worker)).await;
        assert_eq!(read_json(response).await, true);

        let mut shared = shared();
        Arc::get_mut(&mut shared).unwrap().debug_token = Some("test".into());
        let denied = debug_metrics(State(shared.clone()), HeaderMap::new()).await;
        assert_eq!(denied.status(), StatusCode::NOT_FOUND);
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, "Bearer test".parse().unwrap());
        let metrics = debug_metrics(State(shared.clone()), headers.clone()).await;
        let metrics = read_json(metrics).await;
        assert_eq!(metrics["schema_version"], "prts-mcp.rust.metrics/v1");
        assert_eq!(metrics["data_backend"]["preference"], "sqlite");
        let cache = debug_cache(State(shared), headers).await;
        assert_eq!(read_json(cache).await.as_object().unwrap().len(), 11);
    }

    #[tokio::test]
    async fn metrics_parse_once_after_guards_and_count_rejections() {
        let shared = shared();
        let mut parses = 0;
        let mut no_accept = post_headers();
        no_accept.remove(header::ACCEPT);
        let mut forbidden = post_headers();
        forbidden.insert(header::ORIGIN, "null".parse().unwrap());
        for (headers, raw, expected) in [
            (HeaderMap::new(), "", StatusCode::UNSUPPORTED_MEDIA_TYPE),
            (no_accept, "", StatusCode::NOT_ACCEPTABLE),
            (forbidden, "", StatusCode::FORBIDDEN),
            (post_headers(), "{", StatusCode::BAD_REQUEST),
            (
                post_headers(),
                r#"{"method":"tools/call","params":{"name":"search"}}"#,
                StatusCode::BAD_REQUEST,
            ),
            (
                post_headers(),
                r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#,
                StatusCode::OK,
            ),
        ] {
            let response = mcp_endpoint_inner(
                shared.clone(),
                Method::POST,
                Query(Default::default()),
                headers,
                || {
                    parses += 1;
                    assert!(!raw.is_empty(), "body parsed before header guards");
                    parse_bounded_json_body(raw.as_bytes())
                },
            )
            .await;
            assert_eq!(response.status(), expected);
        }
        assert_eq!(parses, 3);
        let metrics = shared.metrics.as_ref().unwrap().snapshot("test", None, &[]);
        assert_eq!(metrics["requests"]["total"], 6);
        assert_eq!(metrics["requests"]["in_flight"], 0);
        assert_eq!(metrics["requests"]["http_errors_total"], 5);
        assert_eq!(metrics["tool_calls"]["by_name"]["search"]["total"], 1);
    }

    #[tokio::test]
    async fn oversized_body_respects_origin_first_and_records_413_in_metrics() {
        let shared = shared();
        let huge = vec![b' '; MAX_HTTP_BODY_BYTES + 16];
        let mut cross_origin = post_headers();
        cross_origin.insert(header::HOST, "api.example".parse().unwrap());
        cross_origin.insert(header::ORIGIN, "https://evil.example".parse().unwrap());
        let resp = mcp_endpoint(
            State(shared.clone()),
            Method::POST,
            Query(Default::default()),
            cross_origin,
            Body::from(huge.clone()),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        let resp = mcp_endpoint(
            State(shared.clone()),
            Method::POST,
            Query(Default::default()),
            post_headers(),
            Body::from(huge),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);

        let broken_stream = tokio_stream::iter([Err::<axum::body::Bytes, io::Error>(
            io::Error::new(io::ErrorKind::ConnectionReset, "stream reset"),
        )]);
        let resp = mcp_endpoint(
            State(shared.clone()),
            Method::POST,
            Query(Default::default()),
            post_headers(),
            Body::from_stream(broken_stream),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        let metrics = shared.metrics.as_ref().unwrap().snapshot("test", None, &[]);
        assert_eq!(metrics["requests"]["total"], 3);
        assert_eq!(metrics["requests"]["http_errors_total"], 3);
    }

    #[test]
    fn bounded_parser_rejects_huge_compact_batch_without_deserializing_65th_item() {
        let mut raw = Vec::from("[");
        for i in 0..MAX_JSONRPC_BATCH_LEN {
            if i > 0 {
                raw.push(b',');
            }
            raw.extend_from_slice(br#"{"id":1,"method":"ping"}"#);
        }
        // A 65th element exceeding serde_json's recursion limit (128) would fail
        // with a recursion error if deserialized; RejectExtra stops before it.
        raw.push(b',');
        raw.extend(std::iter::repeat_n(b'[', 256));
        raw.extend(std::iter::repeat_n(b']', 256));
        raw.push(b']');
        assert!(matches!(
            parse_bounded_json_body(&raw).unwrap(),
            ParsedBody::BatchTooLarge
        ));
    }

    #[tokio::test]
    async fn origin_guard_compares_origin_tuple_and_allows_non_browser_clients() {
        let shared = shared();
        for (origin, host, forwarded_host, forwarded_proto, allowed) in [
            (None, None, None, None, true),
            (
                Some("http://API.example:3000"),
                Some("api.example:3000"),
                None,
                None,
                true,
            ),
            (
                Some("https://API.example:443"),
                Some("api.example:3000"),
                None,
                None,
                false,
            ),
            (
                Some("http://api.example"),
                Some("api.example"),
                None,
                Some("https"),
                false,
            ),
            (
                Some("https://api.example"),
                Some("internal:5102"),
                Some("Api.Example, internal"),
                Some("https, http"),
                true,
            ),
            (
                Some("https://api.example:8443"),
                Some("internal:5102"),
                Some("api.example:8443"),
                Some("https"),
                true,
            ),
            (
                Some("https://api.example:8443"),
                Some("internal:5102"),
                Some("api.example"),
                Some("https"),
                false,
            ),
            (
                Some("http://localhost:80"),
                Some("127.0.0.1"),
                None,
                None,
                true,
            ),
            (
                Some("http://127.0.0.2:6274"),
                Some("127.0.0.1:3000"),
                None,
                None,
                true,
            ),
            (
                Some("http://[::1]:80"),
                Some("LOCALHOST:3000"),
                None,
                None,
                true,
            ),
            (
                Some("http://127.0.0.1"),
                Some("[::1]:3000"),
                None,
                None,
                true,
            ),
            (
                Some("https://api.example"),
                Some("api.example"),
                Some("other, api.example"),
                Some("https"),
                false,
            ),
            (
                Some("http://localhost"),
                Some("api.example"),
                None,
                None,
                false,
            ),
            (Some("https://api.example"), None, None, None, false),
            (
                Some("https://other.example"),
                Some("api.example"),
                None,
                Some("https"),
                false,
            ),
            (Some("null"), Some("localhost"), None, None, false),
            (
                Some("file://localhost"),
                Some("localhost"),
                None,
                None,
                false,
            ),
            (
                Some("http://user@localhost"),
                Some("localhost"),
                None,
                None,
                false,
            ),
            (
                Some("https://localhost/"),
                Some("localhost"),
                None,
                None,
                false,
            ),
            (
                Some("http://localhost:65536"),
                Some("localhost"),
                None,
                None,
                false,
            ),
            (Some("http://[::1"), Some("localhost"), None, None, false),
            (
                Some("http://localhost"),
                Some("localhost:bad"),
                None,
                None,
                false,
            ),
        ] {
            let mut headers = post_headers();
            for (name, value) in [
                ("origin", origin),
                ("host", host),
                ("x-forwarded-host", forwarded_host),
                ("x-forwarded-proto", forwarded_proto),
            ] {
                if let Some(value) = value {
                    headers.insert(name, value.parse().unwrap());
                }
            }
            let response = post(
                &shared,
                headers,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "initialize",
                    "params": {
                        "protocolVersion": "2025-03-26",
                        "capabilities": {},
                        "clientInfo": {"name": "t", "version": "1"}
                    }
                }),
            )
            .await;
            if allowed {
                assert_eq!(response.status(), StatusCode::OK, "{origin:?} {host:?}");
            } else {
                assert_eq!(
                    response.status(),
                    StatusCode::FORBIDDEN,
                    "{origin:?} {host:?}"
                );
                let error = read_json(response).await;
                assert_eq!(error["error"]["code"], -32000);
                assert_eq!(
                    error["error"]["message"],
                    "Forbidden: Cross-origin request rejected"
                );
            }
        }
        let mut headers = post_headers();
        headers.insert(header::HOST, "localhost".parse().unwrap());
        headers.append(header::ORIGIN, "http://localhost".parse().unwrap());
        headers.append(header::ORIGIN, "null".parse().unwrap());
        for method in [Method::GET, Method::DELETE] {
            let response = mcp_endpoint(
                State(shared.clone()),
                method,
                Query(Default::default()),
                headers.clone(),
                Body::empty(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
    }

    fn modern_list() -> Value {
        json!({
            "jsonrpc":"2.0", "id":112, "method":"tools/list",
            "params":{"_meta":{
                "io.modelcontextprotocol/protocolVersion":"2026-07-28",
                "io.modelcontextprotocol/clientInfo":{"name":"x","version":"0"},
                "io.modelcontextprotocol/clientCapabilities":{}
            }}
        })
    }

    #[cfg(repo_tests)]
    #[tokio::test]
    async fn modern_era_boundary_matches_every_frozen_response() {
        let shared = shared();
        let wire: Value = serde_json::from_str(include_str!(
            "../../contracts/wire/http-modern/era-boundary.json"
        ))
        .unwrap();
        for step in wire["steps"].as_array().unwrap() {
            let mut headers = post_headers();
            if let Some(fields) = step["request"]["headers"].as_object() {
                for (key, value) in fields {
                    headers.insert(
                        header::HeaderName::from_bytes(key.as_bytes()).unwrap(),
                        value.as_str().unwrap().parse().unwrap(),
                    );
                }
            }
            let response = post(&shared, headers, &step["request"]["body"]).await;
            let expected = &step["response"];
            assert_eq!(
                response.status().as_u16(),
                expected["status"].as_u64().unwrap() as u16
            );
            let body: Value =
                serde_json::from_str(expected["body_text"].as_str().unwrap()).unwrap();
            assert_eq!(read_json(response).await, body, "{}", step["label"]);
        }
    }

    #[tokio::test]
    async fn modern_header_reports_missing_meta_or_ordered_missing_keys() {
        use crate::protocol::{
            ENVELOPE_CLIENT_CAPABILITIES as CAPS, ENVELOPE_PROTOCOL_VERSION as VERSION,
        };
        let shared = shared();
        for (meta, expected_code, missing) in [
            (json!(null), -32600, Value::Null),
            (json!([]), -32600, Value::Null),
            (json!({}), -32602, json!([VERSION, CAPS])),
            (json!({CAPS:{}}), -32602, json!([VERSION])),
        ] {
            let mut headers = post_headers();
            headers.insert("mcp-protocol-version", "2026-07-28".parse().unwrap());
            let response = post(
                &shared,
                headers,
                &json!({"jsonrpc":"2.0","id":3, "method":"tools/list","params":{"_meta":meta}}),
            )
            .await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let error = read_json(response).await;
            assert_eq!(error["error"]["code"], expected_code);
            if expected_code == -32602 {
                assert_eq!(error["error"]["data"]["envelope"]["missing"], missing);
            }
        }
        // Extension notifications without a `notifications/` prefix are accepted (HTTP 202),
        // and numeric invalid IDs on single HTTP requests echo the numeric ID per SDK 2.0.0.
        let mut ext_headers = post_headers();
        ext_headers.insert("mcp-protocol-version", "2026-07-28".parse().unwrap());
        let ext = json!({"jsonrpc":"2.0","method":"example/event"});
        assert_eq!(
            post(&shared, ext_headers.clone(), &ext).await.status(),
            StatusCode::ACCEPTED
        );
        // Per SDK 2.0.0 `classifyInboundRequest`, any ID-less JSON-RPC message
        // with a string method (including `subscriptions/listen`) is a
        // notification and returns HTTP 202 with a modern version header.
        let idless_listen = json!({"jsonrpc":"2.0","method":"subscriptions/listen"});
        assert_eq!(
            post(&shared, ext_headers.clone(), &idless_listen)
                .await
                .status(),
            StatusCode::ACCEPTED
        );
        let float_id = json!({"jsonrpc":"2.0","id":1.5,"method":"tools/list"});
        let response = post(&shared, ext_headers, &float_id).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let error = read_json(response).await;
        assert_eq!(error["error"]["code"], -32600);
        assert_eq!(error["id"], json!(1.5));
    }

    #[tokio::test]
    async fn envelope_errors_precede_header_mismatches_and_method_dispatch() {
        let shared = shared();
        let body = modern_call();
        for (version, method, name, mismatch) in [
            ("2025-03-26", "tools/list", None, "2025-03-26"),
            ("2026-07-28", "tools/list", None, "tools/list"),
            ("2026-07-28", "tools/call", None, "(missing)"),
            ("2026-07-28", "tools/call", Some("other"), "other"),
            (
                "2026-07-28",
                "tools/call",
                Some("=?base64?!!?="),
                "=?base64?!!?=",
            ),
            ("2026-07-28", "tools/call", Some("=?base64?dGVzdA==?="), ""),
        ] {
            let mut headers = post_headers();
            headers.insert("mcp-protocol-version", version.parse().unwrap());
            headers.insert("mcp-method", method.parse().unwrap());
            if let Some(name) = name {
                headers.insert("mcp-name", name.parse().unwrap());
            }
            let mut invalid = body.clone();
            invalid["params"]["_meta"][crate::protocol::ENVELOPE_PROTOCOL_VERSION] = json!(12);
            let response = post(&shared, headers.clone(), &invalid).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert_eq!(read_json(response).await["error"]["code"], -32602);
            let response = post(&shared, headers, &body).await;
            if mismatch.is_empty() {
                assert_eq!(response.status(), StatusCode::OK);
                assert_eq!(
                    read_json(response).await["error"]["message"],
                    "Tool test not found"
                );
            } else {
                assert_eq!(response.status(), StatusCode::BAD_REQUEST);
                let error = read_json(response).await;
                assert_eq!(error["error"]["code"], -32020);
                assert_eq!(error["error"]["data"]["mismatch"]["header"], mismatch);
            }
        }
    }

    fn modern_call() -> Value {
        let mut call = modern_list();
        call["method"] = json!("tools/call");
        call["params"]["name"] = json!("test");
        call
    }

    #[tokio::test]
    async fn modern_batches_are_rejected_before_dispatch() {
        let mut shared = shared();
        Arc::get_mut(&mut shared).unwrap().tools = Arc::new(vec![ToolEntry {
            name: "test",
            declaration: json!({}),
            dispatch: |_, _| panic!("modern batch must not invoke tools"),
        }]);
        let mut headers = post_headers();
        for batch in [
            json!([modern_list()]),
            json!([modern_list(), modern_call()]),
            json!([modern_call()]),
        ] {
            let response = post(&shared, headers.clone(), &batch).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let error = read_json(response).await;
            assert_eq!(error["error"]["code"], -32600);
            assert_eq!(error["id"], Value::Null);
        }

        // Even with matching routing headers and a modern tools/call element,
        // batches claiming the modern envelope are rejected before dispatch.
        headers.insert("mcp-protocol-version", "2026-07-28".parse().unwrap());
        headers.insert("mcp-method", "tools/call".parse().unwrap());
        headers.insert("mcp-name", "test".parse().unwrap());
        let response = post(&shared, headers, &json!([modern_call()])).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let error = read_json(response).await;
        assert_eq!(error["error"]["code"], -32600);
        assert_eq!(error["id"], Value::Null);
    }

    #[tokio::test]
    async fn empty_mcp_name_is_ignored_on_nameless_methods_and_checked_on_named_methods() {
        let shared = shared();
        for method in ["server/discover", "tools/list"] {
            let mut body = modern_list();
            body["method"] = json!(method);
            let mut headers = post_headers();
            headers.insert("mcp-protocol-version", "2026-07-28".parse().unwrap());
            headers.insert("mcp-method", method.parse().unwrap());
            headers.insert("mcp-name", "".parse().unwrap());
            let response = post(&shared, headers.clone(), &body).await;
            assert_eq!(response.status(), StatusCode::OK, "{method}");

            // Duplicate Mcp-Name headers are still rejected.
            headers.append("mcp-name", "".parse().unwrap());
            let dup = post(&shared, headers, &body).await;
            assert_eq!(dup.status(), StatusCode::BAD_REQUEST, "{method} dup");
            assert_eq!(read_json(dup).await["error"]["code"], -32020);
        }

        // Named methods still compare decoded empty Mcp-Name against body params.name.
        let mut call_headers = post_headers();
        call_headers.insert("mcp-protocol-version", "2026-07-28".parse().unwrap());
        call_headers.insert("mcp-method", "tools/call".parse().unwrap());
        call_headers.insert("mcp-name", "".parse().unwrap());
        let response = post(&shared, call_headers, &modern_call()).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(read_json(response).await["error"]["code"], -32020);
    }

    #[tokio::test]
    async fn initialize_with_invalid_or_missing_modern_envelope_and_modern_header_returns_32020() {
        let shared = shared();
        let invalid_envelope = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": null
                }
            }
        });
        let missing_envelope = json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26"
            }
        });
        for body in [&invalid_envelope, &missing_envelope] {
            for with_method in [false, true] {
                let mut headers = post_headers();
                headers.insert("mcp-protocol-version", "2026-07-28".parse().unwrap());
                if with_method {
                    headers.insert("mcp-method", "initialize".parse().unwrap());
                }
                let response = post(&shared, headers, body).await;
                assert_eq!(response.status(), StatusCode::BAD_REQUEST);
                let actual = read_json(response).await;
                assert_eq!(actual["error"]["code"], -32020);
                assert_eq!(actual["error"]["data"]["mismatch"]["header"], "2026-07-28");
                assert_eq!(actual["id"], body["id"]);
            }
        }
    }

    #[tokio::test]
    async fn legacy_requests_ignore_modern_method_and_name_headers() {
        let shared = shared();
        let init = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "t", "version": "1"}
            }
        });
        for version in [None, Some("2025-03-26")] {
            let mut headers = post_headers();
            if let Some(version) = version {
                headers.insert("mcp-protocol-version", version.parse().unwrap());
            }
            headers.insert("mcp-name", header::HeaderValue::from_static(""));
            let response = post(&shared, headers.clone(), &init).await;
            assert_eq!(response.status(), StatusCode::OK);
            headers.insert(
                "mcp-session-id",
                response.headers()["mcp-session-id"].clone(),
            );
            headers.append("mcp-name", "unrelated".parse().unwrap());
            headers.insert("mcp-method", "other,method".parse().unwrap());
            let ping = json!({"jsonrpc":"2.0","id":2,"method":"ping"});
            let response = post(&shared, headers, &ping).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response.headers()[header::CONTENT_TYPE],
                "text/event-stream"
            );
        }
    }

    #[tokio::test]
    async fn modern_request_ids_require_strings_or_safe_integers() {
        let shared = shared();
        let mut headers = post_headers();
        headers.insert("mcp-protocol-version", "2026-07-28".parse().unwrap());
        headers.insert("mcp-method", "tools/list".parse().unwrap());
        let mut body = modern_list();
        for id in [
            json!(""),
            json!("1"),
            json!(1.0),
            json!(9_007_199_254_740_991_i64),
            json!(-9_007_199_254_740_991_i64),
        ] {
            body["id"] = id;
            let response = post(&shared, headers.clone(), &body).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(read_json(response).await["id"], body["id"]);
        }
        body["id"] = Value::Null;
        for params in [body["params"].clone(), json!({})] {
            body["params"] = params;
            let response = post(&shared, headers.clone(), &body).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert_eq!(read_json(response).await["error"]["code"], -32600);
        }
    }

    #[tokio::test]
    async fn notification_header_fallback_rejects_non_object_meta() {
        let shared = shared();
        let mut headers = post_headers();
        headers.insert("mcp-protocol-version", "2026-07-28".parse().unwrap());
        let mut body =
            json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":7}});
        assert_eq!(
            post(&shared, headers.clone(), &body).await.status(),
            StatusCode::ACCEPTED
        );
        for meta in [
            json!([]),
            Value::Null,
            json!("bad"),
            json!(false),
            json!(42),
        ] {
            body["params"]["_meta"] = meta;
            let response = post(&shared, headers.clone(), &body).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let error = read_json(response).await;
            assert_eq!(error["error"]["code"], -32600);
            assert_eq!(error["id"], Value::Null);
        }
    }

    #[tokio::test]
    async fn notification_parameters_are_checked_before_header_fallback() {
        let shared = shared();
        let mut headers = post_headers();
        headers.insert("mcp-protocol-version", "2026-07-28".parse().unwrap());
        let mut body = json!({"jsonrpc":"2.0","method":"notifications/cancelled"});
        assert_eq!(
            post(&shared, headers.clone(), &body).await.status(),
            StatusCode::ACCEPTED
        );
        for params in [
            json!([]),
            Value::Null,
            json!({"_meta":{"progressToken":false}}),
            json!({"_meta":{"progressToken":null}}),
            json!({"_meta":{"progressToken":1.5}}),
            json!({"_meta":{"progressToken":9007199254740992_i64}}),
            json!({"_meta":{"progressToken":false,"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}),
        ] {
            body["params"] = params;
            let response = post(&shared, headers.clone(), &body).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{body}");
            let error = read_json(response).await;
            assert_eq!(error["error"]["code"], -32600);
            assert_eq!(error.get("id"), Some(&Value::Null));
        }
        for token in [json!("progress"), json!(-9007199254740991_i64)] {
            body["params"] = json!({"_meta":{"progressToken":token}});
            assert_eq!(
                post(&shared, headers.clone(), &body).await.status(),
                StatusCode::ACCEPTED
            );
        }
        // Malformed outer JSON-RPC shape (e.g. jsonrpc != "2.0") or invalid
        // related-task metadata must also fail with HTTP 400 / -32600.
        for bad in [
            json!({"jsonrpc":"1.0","method":"notifications/cancelled","params":{"requestId":7}}),
            json!({"method":"notifications/cancelled"}),
            json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"_meta":{"io.modelcontextprotocol/related-task":false}}}),
        ] {
            let response = post(&shared, headers.clone(), &bad).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{bad}");
            let error = read_json(response).await;
            assert_eq!(error["error"]["code"], -32600);
            assert_eq!(error.get("id"), Some(&Value::Null));
        }
    }

    #[tokio::test]
    async fn headerless_modern_batch_still_requires_routing_headers_for_named_calls() {
        let shared = shared();
        let batch = json!([{
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "list_stages",
                "arguments": {},
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": {}
                }
            }
        }]);
        let response = post(&shared, post_headers(), &batch).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let error = read_json(response).await;
        assert_eq!(error["error"]["code"], -32600);
        assert_eq!(error["id"], Value::Null);

        // Wrapping a request with an invalid ID in a batch must still fail with
        // -32600 before early missing-envelope or duplicate-header errors.
        let invalid_id_batch = json!([{"jsonrpc":"2.0","id":true,"method":"tools/list"}]);
        let mut modern_headers = post_headers();
        modern_headers.insert("mcp-protocol-version", "2026-07-28".parse().unwrap());
        let response = post(&shared, modern_headers.clone(), &invalid_id_batch).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let error = read_json(response).await;
        assert_eq!(error["error"]["code"], -32600);
        assert_eq!(error["id"], Value::Null);

        modern_headers.append("mcp-protocol-version", "2026-07-28".parse().unwrap());
        let response = post(&shared, modern_headers, &invalid_id_batch).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let error = read_json(response).await;
        assert_eq!(error["error"]["code"], -32600);
        assert_eq!(error["id"], Value::Null);

        // Envelope-free arrays (including notification-only arrays) always
        // classify as legacy per SDK 2.0.0 `classifyBatch`, so a sessionless
        // notification-only array with a modern version header returns HTTP 400 / -32000
        // rather than HTTP 202.
        let notif_batch = json!([{"jsonrpc":"2.0","method":"notifications/cancelled"}]);
        let mut modern_version_only = post_headers();
        modern_version_only.insert("mcp-protocol-version", "2026-07-28".parse().unwrap());
        let response = post(&shared, modern_version_only.clone(), &notif_batch).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(read_json(response).await["error"]["code"], -32000);

        let multi = json!([
            {"jsonrpc":"2.0","id":7,"method":"tools/list"},
            {"jsonrpc":"2.0","id":9,"method":"tools/list"}
        ]);
        let response = post(&shared, modern_version_only, &multi).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(read_json(response).await["error"]["code"], -32000);

        let bad_meta = json!({
            "jsonrpc":"2.0","id":7,"method":"tools/list",
            "params":{"_meta":{"progressToken":false}}
        });
        let mut single_modern = post_headers();
        single_modern.insert("mcp-protocol-version", "2026-07-28".parse().unwrap());
        let response = post(&shared, single_modern.clone(), &bad_meta).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let error = read_json(response).await;
        assert_eq!(error["error"]["code"], -32600);
        assert_eq!(error["id"], 7);

        let batch_bad_meta = json!([
            bad_meta,
            {"jsonrpc":"2.0","id":9,"method":"tools/list"}
        ]);
        let response = post(&shared, single_modern, &batch_bad_meta).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let error = read_json(response).await;
        assert_eq!(error["error"]["code"], -32600);
        assert_eq!(error["id"], Value::Null);
    }

    #[tokio::test]
    async fn modern_http_notifications_check_routing_without_request_metadata() {
        use crate::protocol::{
            ENVELOPE_CLIENT_CAPABILITIES as CAPS, ENVELOPE_CLIENT_INFO as INFO,
            ENVELOPE_PROTOCOL_VERSION as VERSION, MODERN_PROTOCOL_VERSION as MODERN,
        };

        let shared = shared();
        let mut headers = post_headers();
        headers.insert("mcp-protocol-version", MODERN.parse().unwrap());
        let mut body =
            json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":7}});
        // The HTTP header can supply a notification's revision by itself.
        assert_eq!(
            post(&shared, headers.clone(), &body).await.status(),
            StatusCode::ACCEPTED
        );
        for meta in [
            json!({VERSION:MODERN}),
            json!({VERSION:MODERN,CAPS:null,INFO:false}),
        ] {
            body["params"]["_meta"] = meta;
            for routing in [post_headers(), headers.clone()] {
                let response = post(&shared, routing, &body).await;
                assert_eq!(response.status(), StatusCode::ACCEPTED);
            }
        }

        for (version, method, expected) in [
            (json!(MODERN), "notifications/progress", -32020),
            (json!("2025-03-26"), "notifications/cancelled", -32020),
            (json!(42), "notifications/cancelled", -32602),
        ] {
            headers.insert("mcp-method", method.parse().unwrap());
            body["params"]["_meta"][VERSION] = version;
            let response = post(&shared, headers.clone(), &body).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert_eq!(read_json(response).await["error"]["code"], expected);
        }
        body["params"]["_meta"][VERSION] = json!("2099-01-01");
        let unsupported = post(&shared, post_headers(), &body).await;
        assert_eq!(unsupported.status(), StatusCode::BAD_REQUEST);
        assert_eq!(read_json(unsupported).await["error"]["code"], -32022);

        // Pre-2026 notifications preserve -32022 even when Mcp-Method is empty
        // or disagrees, and supported modern requests with an empty Mcp-Method
        // preserve structured error.data.mismatch matching SDK 2.0.0.
        let mut legacy_notif_headers = post_headers();
        legacy_notif_headers.insert("mcp-protocol-version", "2025-06-18".parse().unwrap());
        legacy_notif_headers.insert("mcp-method", "".parse().unwrap());
        body["params"]["_meta"][VERSION] = json!("2025-06-18");
        let empty_method_legacy = post(&shared, legacy_notif_headers, &body).await;
        assert_eq!(empty_method_legacy.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            read_json(empty_method_legacy).await["error"]["code"],
            -32022
        );

        let mut empty_method_modern = post_headers();
        empty_method_modern.insert("mcp-protocol-version", MODERN.parse().unwrap());
        empty_method_modern.insert("mcp-method", "".parse().unwrap());
        let modern_req_resp = post(&shared, empty_method_modern, &modern_list()).await;
        assert_eq!(modern_req_resp.status(), StatusCode::BAD_REQUEST);
        let modern_req_err = read_json(modern_req_resp).await;
        assert_eq!(modern_req_err["error"]["code"], -32020);
        assert_eq!(modern_req_err["error"]["data"]["mismatch"]["header"], "");

        // Pre-2026 notifications preserve -32022 even when Mcp-Method disagrees.
        let mut legacy_notif_headers = post_headers();
        legacy_notif_headers.insert("mcp-protocol-version", "2025-03-26".parse().unwrap());
        legacy_notif_headers.insert("mcp-method", "notifications/progress".parse().unwrap());
        body["params"]["_meta"][VERSION] = json!("2025-03-26");
        let legacy_unsupported = post(&shared, legacy_notif_headers, &body).await;
        assert_eq!(legacy_unsupported.status(), StatusCode::BAD_REQUEST);
        assert_eq!(read_json(legacy_unsupported).await["error"]["code"], -32022);

        body["params"]["_meta"] = json!({VERSION:MODERN});
        body["id"] = json!(1);
        let request = post(&shared, headers, &body).await;
        assert_eq!(request.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            read_json(request).await["error"]["data"]["envelope"]["key"],
            CAPS
        );
    }

    #[tokio::test]
    async fn idless_modern_tool_call_never_dispatches() {
        let mut shared = shared();
        Arc::get_mut(&mut shared).unwrap().tools = Arc::new(vec![ToolEntry {
            name: "test",
            declaration: json!({}),
            dispatch: |_, _| panic!("notification invoked a tool"),
        }]);
        let mut body = modern_call();
        body.as_object_mut().unwrap().remove("id");
        let mut headers = post_headers();
        headers.insert("mcp-protocol-version", "2026-07-28".parse().unwrap());
        for field in [
            None,
            Some(("mcp-method", "tools/call")),
            Some(("mcp-name", "test")),
        ] {
            if let Some((key, value)) = field {
                headers.insert(key, value.parse().unwrap());
            }
            let response = post(&shared, headers.clone(), &body).await;
            assert_eq!(response.status(), StatusCode::ACCEPTED);
        }
        body["params"]["_meta"]
            .as_object_mut()
            .unwrap()
            .remove(crate::protocol::ENVELOPE_CLIENT_CAPABILITIES);
        // Structural notification (no `id`) still returns 202 without invoking
        // the tool, matching SDK 2.0.0 `classifyNotificationBody`.
        let response = post(&shared, headers.clone(), &body).await;
        assert_eq!(response.status(), StatusCode::ACCEPTED);

        // SDK 2.0.0: ID-less `subscriptions/listen` with only modern version
        // header and ID-less `ping` with `clientCapabilities: null` both return 202.
        let listen = json!({"jsonrpc":"2.0","method":"subscriptions/listen"});
        let mut version_only = post_headers();
        version_only.insert("mcp-protocol-version", "2026-07-28".parse().unwrap());
        assert_eq!(
            post(&shared, version_only.clone(), &listen).await.status(),
            StatusCode::ACCEPTED
        );
        let ping = json!({
            "jsonrpc": "2.0",
            "method": "ping",
            "params": {
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": null
                }
            }
        });
        assert_eq!(
            post(&shared, version_only, &ping).await.status(),
            StatusCode::ACCEPTED
        );

        // Envelope-free legacy batch on an established session:
        // 1) With a modern MCP-Protocol-Version header, legacy session
        //    validateProtocolVersion rejects it with HTTP 400 / -32000.
        // 2) With a legacy version header, an ID-less tools/call element must
        //    never invoke the tool or emit a response for it.
        let session_id = shared.sessions.create(OutputChannel::Content).await;
        let mut modern_on_legacy = post_headers();
        modern_on_legacy.insert("mcp-session-id", session_id.parse().unwrap());
        modern_on_legacy.insert("mcp-protocol-version", "2026-07-28".parse().unwrap());
        let mixed_legacy_batch = json!([
            {"jsonrpc":"2.0","method":"tools/call","params":{"name":"test","arguments":{}}},
            {"jsonrpc":"2.0","id":5,"method":"ping"}
        ]);
        let rejected = post(&shared, modern_on_legacy, &mixed_legacy_batch).await;
        assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
        assert_eq!(read_json(rejected).await["error"]["code"], -32000);

        let mut legacy_headers = post_headers();
        legacy_headers.insert("mcp-session-id", session_id.parse().unwrap());
        legacy_headers.insert("mcp-protocol-version", "2025-03-26".parse().unwrap());
        let response = post(&shared, legacy_headers, &mixed_legacy_batch).await;
        assert_eq!(response.status(), StatusCode::OK);
        let sse = std::str::from_utf8(
            &axum::body::to_bytes(response.into_body(), 10_000)
                .await
                .unwrap(),
        )
        .unwrap()
        .to_owned();
        assert_eq!(sse.matches("event: message\n").count(), 1);
        assert!(sse.contains("\"id\":5"));
        assert!(!sse.contains("\"id\":null"));

        // Malformed notification later in a legacy batch must reject the batch
        // before any preceding `tools/call` executes.
        let mut legacy_headers = post_headers();
        legacy_headers.insert("mcp-session-id", session_id.parse().unwrap());
        legacy_headers.insert("mcp-protocol-version", "2025-03-26".parse().unwrap());
        let bad_notif_batch = json!([
            {"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"test","arguments":{}}},
            {"jsonrpc":"2.0","method":"initialize","params":[]}
        ]);
        let response = post(&shared, legacy_headers.clone(), &bad_notif_batch).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let error = read_json(response).await;
        assert_eq!(error["error"]["code"], -32600);
        assert_eq!(error["id"], Value::Null);

        // Invalid request ID later in a legacy batch must also reject before
        // any preceding `tools/call` executes.
        let bad_id_batch = json!([
            {"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"test","arguments":{}}},
            {"jsonrpc":"2.0","id":true,"method":"ping"}
        ]);
        let response = post(&shared, legacy_headers.clone(), &bad_id_batch).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let error = read_json(response).await;
        assert_eq!(error["error"]["code"], -32600);
        assert_eq!(error["id"], Value::Null);

        // Malformed ID-bearing request later in a legacy batch must also reject
        // before any preceding `tools/call` executes.
        let bad_params_batch = json!([
            {"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"test","arguments":{}}},
            {"jsonrpc":"2.0","id":9,"method":"ping","params":[]}
        ]);
        let response = post(&shared, legacy_headers.clone(), &bad_params_batch).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let error = read_json(response).await;
        assert_eq!(error["error"]["code"], -32600);
        assert_eq!(error["id"], Value::Null);

        // Posted JSON-RPC result with malformed `_meta` must reject singly and in batches.
        let bad_result = json!({"jsonrpc":"2.0","id":1,"result":{"_meta":3}});
        let response = post(&shared, legacy_headers.clone(), &bad_result).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(read_json(response).await["error"]["code"], -32600);
        let bad_result_batch = json!([
            {"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"test","arguments":{}}},
            bad_result
        ]);
        let response = post(&shared, legacy_headers.clone(), &bad_result_batch).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let error = read_json(response).await;
        assert_eq!(error["error"]["code"], -32600);
        assert_eq!(error["id"], Value::Null);

        // Valid ID-less JSON-RPC error responses (including extension fields in
        // `error`) are accepted (HTTP 202 singly and non-failing in a legacy
        // batch) matching SDK 2.0.0.
        let idless_error = json!({
            "jsonrpc": "2.0",
            "error": {"code": -32700, "message": "Parse error", "reason": "extra"}
        });
        // Valid posted responses carrying a modern protocol version header
        // classify as legacy before modern routing headers (consistent with batches).
        let mut modern_version = post_headers();
        modern_version.insert("mcp-protocol-version", "2026-07-28".parse().unwrap());
        let no_session_resp = post(&shared, modern_version.clone(), &idless_error).await;
        assert_eq!(no_session_resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(read_json(no_session_resp).await["error"]["code"], -32000);
        let mut modern_on_legacy_resp = modern_version;
        modern_on_legacy_resp.insert("mcp-session-id", session_id.parse().unwrap());
        let wrong_ver_resp = post(&shared, modern_on_legacy_resp, &idless_error).await;
        assert_eq!(wrong_ver_resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(read_json(wrong_ver_resp).await["error"]["code"], -32000);

        assert_eq!(
            post(&shared, legacy_headers.clone(), &idless_error)
                .await
                .status(),
            StatusCode::ACCEPTED
        );
        let batch_with_error = json!([
            idless_error,
            {"jsonrpc":"2.0","id":7,"method":"ping"}
        ]);
        let response = post(&shared, legacy_headers, &batch_with_error).await;
        assert_eq!(response.status(), StatusCode::OK);
        let sse = std::str::from_utf8(
            &axum::body::to_bytes(response.into_body(), 10_000)
                .await
                .unwrap(),
        )
        .unwrap()
        .to_owned();
        assert_eq!(sse.matches("event: message\n").count(), 1);
        assert!(sse.contains("\"id\":7"));

        // ID-less or invalid-ID initialize without a session must not create an orphan session.
        let before = shared.sessions.observations().await.len();
        let idless_init = json!({"jsonrpc":"2.0","method":"initialize"});
        let response = post(&shared, post_headers(), &idless_init).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(read_json(response).await["error"]["code"], -32000);
        for bad_id in [Value::Null, json!(true), json!(1.5)] {
            let bad_init = json!({"jsonrpc":"2.0","id":bad_id,"method":"initialize"});
            let response = post(&shared, post_headers(), &bad_init).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert_eq!(read_json(response).await["error"]["code"], -32600);
        }
        assert_eq!(shared.sessions.observations().await.len(), before);
        let mut headers = post_headers();
        headers.insert("mcp-protocol-version", "2025-03-26".parse().unwrap());
        let init_with_legacy_meta = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "t", "version": "1"},
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2025-03-26"
                }
            }
        });
        let response = post(&shared, headers, &init_with_legacy_meta).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().contains_key("mcp-session-id"));

        // An `initialize` carrying only a partial modern `_meta` claim and
        // missing legacy handshake fields must NOT allocate a session.
        let before = shared.sessions.observations().await.len();
        let partial_meta_init = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "initialize",
            "params": {
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28"
                }
            }
        });
        let response = post(&shared, post_headers(), &partial_meta_init).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(read_json(response).await["error"]["code"], -32000);
        // Same incomplete initialize with a stale session ID must also return
        // 400/-32000 (not 404/-32002) and allocate no session.
        let mut stale_headers = post_headers();
        stale_headers.insert("mcp-session-id", "stale-session-id".parse().unwrap());
        let response = post(&shared, stale_headers, &partial_meta_init).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(read_json(response).await["error"]["code"], -32000);

        // Invalid legacy `capabilities.tasks` must also fail before creating a session.
        let bad_tasks_init = json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": { "tasks": true },
                "clientInfo": {"name": "t", "version": "1"},
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2025-03-26"
                }
            }
        });
        let response = post(&shared, post_headers(), &bad_tasks_init).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(read_json(response).await["error"]["code"], -32000);
        assert_eq!(shared.sessions.observations().await.len(), before);
    }

    #[tokio::test]
    async fn malformed_envelope_precedes_empty_or_combined_routing_headers() {
        let shared = shared();
        let version_only_request = json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/list",
            "params": {
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28"
                }
            }
        });
        for bad_method in ["", "tools/list, tools/call"] {
            let mut headers = post_headers();
            headers.insert("mcp-protocol-version", "2026-07-28".parse().unwrap());
            headers.insert("mcp-method", bad_method.parse().unwrap());
            let response = post(&shared, headers, &version_only_request).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let error = read_json(response).await;
            assert_eq!(error["error"]["code"], -32602);
            assert_eq!(
                error["error"]["data"]["envelope"]["key"],
                crate::protocol::ENVELOPE_CLIENT_CAPABILITIES
            );
        }

        // Missing-envelope errors (-32602 with data.envelope.missing) also
        // precede empty or combined Mcp-Method headers on non-initialize requests.
        let no_meta_request = json!({"jsonrpc":"2.0","id":10,"method":"tools/list"});
        for bad_method in ["", "tools/list, tools/call"] {
            let mut headers = post_headers();
            headers.insert("mcp-protocol-version", "2026-07-28".parse().unwrap());
            headers.insert("mcp-method", bad_method.parse().unwrap());
            let response = post(&shared, headers, &no_meta_request).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let error = read_json(response).await;
            assert_eq!(error["error"]["code"], -32602);
            assert_eq!(
                error["error"]["data"]["envelope"]["missing"],
                json!(["_meta"])
            );
        }

        // Initialize without a valid modern envelope with a modern version header
        // preserves its structured `-32020` data.mismatch even when Mcp-Method is empty.
        let init_no_env = json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "initialize",
            "params": {"protocolVersion": "2025-03-26"}
        });
        let mut init_headers = post_headers();
        init_headers.insert("mcp-protocol-version", "2026-07-28".parse().unwrap());
        init_headers.insert("mcp-method", "".parse().unwrap());
        let response = post(&shared, init_headers, &init_no_env).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let error = read_json(response).await;
        assert_eq!(error["error"]["code"], -32020);
        assert_eq!(error["error"]["data"]["mismatch"]["header"], "2026-07-28");
    }

    #[tokio::test]
    async fn invalid_id_precedes_routing_header_errors() {
        let shared = shared();
        for (field, value) in [
            ("mcp-protocol-version", "2026-07-28"),
            ("mcp-method", "tools/list"),
            ("mcp-name", ""),
        ] {
            let mut headers = post_headers();
            headers.insert("mcp-protocol-version", "2026-07-28".parse().unwrap());
            headers.insert("mcp-method", "tools/list".parse().unwrap());
            headers.append(field, value.parse().unwrap());
            for id in [
                json!(true),
                json!({}),
                json!([]),
                json!(1.5),
                json!(9007199254740992_i64),
            ] {
                let mut body = modern_list();
                body["id"] = id;
                let response = post(&shared, headers.clone(), &body).await;
                assert_eq!(response.status(), StatusCode::BAD_REQUEST);
                let error = read_json(response).await;
                assert_eq!(error["error"]["code"], -32600);
                let expected_id = if body["id"].is_number() {
                    &body["id"]
                } else {
                    &Value::Null
                };
                assert_eq!(error.get("id"), Some(expected_id));
            }
        }
    }

    #[tokio::test]
    async fn literal_comma_in_resource_uri_is_allowed_only_in_a_single_matching_header() {
        let shared = shared();
        let uri = "data:text/plain,hello";
        let mut body = modern_list();
        body["method"] = json!("resources/read");
        body["params"]["uri"] = json!(uri);
        let mut headers = post_headers();
        headers.insert("mcp-protocol-version", "2026-07-28".parse().unwrap());
        headers.insert("mcp-method", "resources/read".parse().unwrap());
        headers.insert("mcp-name", uri.parse().unwrap());
        // resources/read is unsupported, so passing routing reaches method dispatch.
        let response = post(&shared, headers.clone(), &body).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(read_json(response).await["error"]["code"], -32601);

        headers.append("mcp-name", uri.parse().unwrap());
        let response = post(&shared, headers, &body).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(read_json(response).await["error"]["code"], -32020);
    }

    #[tokio::test]
    async fn duplicate_or_combined_routing_headers_are_rejected_before_dispatch() {
        let shared = shared();
        let mut base = post_headers();
        let fields = [
            ("mcp-protocol-version", "2026-07-28"),
            ("mcp-method", "tools/call"),
            ("mcp-name", "test"),
        ];
        for (key, value) in fields {
            base.insert(key, value.parse().unwrap());
        }
        for (key, value) in fields {
            for extra in [value, "other", "combined"] {
                let mut headers = base.clone();
                if extra == "combined" {
                    headers.insert(key, format!("{value}, other").parse().unwrap());
                } else {
                    headers.append(key, extra.parse().unwrap());
                }
                let response = post(&shared, headers, &modern_call()).await;
                assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{key}");
                let body = read_json(response).await;
                assert_eq!(body["error"]["code"], -32020);
                assert_eq!(body["id"], 112);
                assert!(
                    body["error"]["data"]["mismatch"]["header"].is_string()
                        && body["error"]["data"]["mismatch"]["body"].is_string(),
                    "ambiguous {key} header must include structured data.mismatch: {body}"
                );
            }
        }

        // Combined Mcp-Method and empty MCP-Protocol-Version on modern
        // tools/list both preserve SDK 2.0.0 data.mismatch diagnostics.
        let mut combined_method = post_headers();
        combined_method.insert("mcp-protocol-version", "2026-07-28".parse().unwrap());
        combined_method.insert("mcp-method", "tools/list, other".parse().unwrap());
        let resp = post(&shared, combined_method, &modern_list()).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let body = read_json(resp).await;
        assert_eq!(body["error"]["code"], -32020);
        assert_eq!(
            body["error"]["data"]["mismatch"]["header"],
            "tools/list, other"
        );
        assert!(body["error"]["data"]["mismatch"]["body"]
            .as_str()
            .unwrap()
            .contains("tools/list, other"));

        let mut empty_version = post_headers();
        empty_version.insert("mcp-protocol-version", "".parse().unwrap());
        empty_version.insert("mcp-method", "tools/list".parse().unwrap());
        let resp = post(&shared, empty_version, &modern_list()).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let body = read_json(resp).await;
        assert_eq!(body["error"]["code"], -32020);
        assert_eq!(body["error"]["data"]["mismatch"]["header"], "");
        assert!(body["error"]["data"]["mismatch"]["body"]
            .as_str()
            .unwrap()
            .contains("2026-07-28"));

        // Non-ASCII Mcp-Name on a nameless method is ignored on valid modern
        // requests and never masks missing-envelope -32602 diagnostics.
        let mut non_ascii_name = post_headers();
        non_ascii_name.insert("mcp-protocol-version", "2026-07-28".parse().unwrap());
        non_ascii_name.insert("mcp-method", "tools/list".parse().unwrap());
        non_ascii_name.insert(
            "mcp-name",
            header::HeaderValue::from_bytes("é".as_bytes()).unwrap(),
        );
        let resp = post(&shared, non_ascii_name.clone(), &modern_list()).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let bare_list = json!({"jsonrpc": "2.0", "id": 5, "method": "tools/list"});
        let resp = post(&shared, non_ascii_name, &bare_list).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(read_json(resp).await["error"]["code"], -32602);

        // Batch rejection checks elements in order: an earlier invalid element
        // reports the batch-invalid error instead of a later modern element.
        let ordered_batch = json!([null, modern_list()]);
        let resp = post(&shared, post_headers(), &ordered_batch).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let body = read_json(resp).await;
        assert_eq!(body["error"]["code"], -32600);
        assert_eq!(body["id"], Value::Null);
        assert_eq!(
            body["error"]["message"],
            "Bad Request: JSON-RPC batch contains an invalid message"
        );

        // Notification header mismatches emit notification-specific wording in
        // both error.message and error.data.mismatch.body.
        let modern_notif = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
            "params": {
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28"
                }
            }
        });
        let mut notif_ver = post_headers();
        notif_ver.insert("mcp-protocol-version", "2025-11-25".parse().unwrap());
        let resp = post(&shared, notif_ver, &modern_notif).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let body = read_json(resp).await;
        assert_eq!(body["error"]["code"], -32020);
        assert_eq!(body["error"]["data"]["mismatch"]["header"], "2025-11-25");
        assert_eq!(
            body["error"]["data"]["mismatch"]["body"],
            "the notification envelope names protocol version 2026-07-28 but the MCP-Protocol-Version header names 2025-11-25"
        );
        let mut notif_method = post_headers();
        notif_method.insert("mcp-protocol-version", "2026-07-28".parse().unwrap());
        notif_method.insert("mcp-method", "tools/list".parse().unwrap());
        let resp = post(&shared, notif_method, &modern_notif).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let body = read_json(resp).await;
        assert_eq!(body["error"]["code"], -32020);
        assert_eq!(body["error"]["data"]["mismatch"]["header"], "tools/list");
        assert_eq!(
            body["error"]["data"]["mismatch"]["body"],
            "the notification body names method notifications/initialized but the Mcp-Method header names tools/list"
        );
    }

    #[tokio::test]
    async fn modern_status_matches_era_boundary_and_prioritizes_not_found() {
        let shared = shared();
        // era-boundary.json requests 112 (unsupported) and 113 (partial).
        let valid = modern_list();
        let mut unsupported = valid.clone();
        unsupported["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] =
            json!("1999-01-01");
        let invalid = json!({
            "jsonrpc":"2.0", "id":113, "method":"tools/list",
            "params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}
        });
        for (body, version, code) in [
            (&unsupported, "1999-01-01", -32022),
            (&invalid, "2026-07-28", -32602),
        ] {
            let mut headers = post_headers();
            headers.insert("mcp-protocol-version", version.parse().unwrap());
            headers.insert("mcp-method", "tools/list".parse().unwrap());
            let response = post(&shared, headers, body).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let actual = read_json(response).await;
            assert_eq!(actual["error"]["code"], code);
            assert_eq!(actual["id"], body["id"]);
        }
        let mut unknown = valid.clone();
        unknown["method"] = json!("unknown");
        let mut unknown_headers = post_headers();
        unknown_headers.insert("mcp-protocol-version", "2026-07-28".parse().unwrap());
        unknown_headers.insert("mcp-method", "unknown".parse().unwrap());
        let response = post(&shared, unknown_headers, &unknown).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(read_json(response).await["error"]["code"], -32601);
    }

    #[tokio::test]
    async fn batch_limit_precedes_dispatch_in_both_eras() {
        let shared = shared();
        let id = shared.sessions.create(OutputChannel::Content).await;
        let mut headers = post_headers();
        headers.insert("mcp-session-id", id.parse().unwrap());
        let mut batch =
            vec![json!({"jsonrpc":"2.0","method":"ping","id":1}); MAX_JSONRPC_BATCH_LEN];
        let response = post(&shared, headers.clone(), &json!(batch)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 10000)
            .await
            .unwrap();
        assert_eq!(
            std::str::from_utf8(&bytes)
                .unwrap()
                .matches("event: message\n")
                .count(),
            64
        );
        for extra in [
            json!(null),
            json!({"params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}),
        ] {
            batch.push(extra);
            let response = post(&shared, headers.clone(), &json!(batch)).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let error = read_json(response).await;
            assert_eq!(error["error"]["code"], -32600);
            assert_eq!(error["id"], Value::Null);
            batch.pop();
        }
    }

    #[tokio::test]
    async fn oversized_json_and_sse_batches_return_only_an_error() {
        let mut shared = shared();
        Arc::get_mut(&mut shared).unwrap().tools = Arc::new(vec![ToolEntry {
            name: "large",
            declaration: json!({"description": "x".repeat(1024 * 1024)}),
            dispatch: |_, _| unreachable!(),
        }]);
        let session = shared.sessions.create(OutputChannel::Content).await;
        let mut headers = post_headers();
        headers.insert("mcp-session-id", session.parse().unwrap());
        for request in [
            modern_list(),
            json!({"jsonrpc":"2.0","method":"tools/list","id":1}),
        ] {
            let batch = Value::Array(vec![request; 32]);
            let response = post(&shared, headers.clone(), &batch).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
            assert_eq!(read_json(response).await["error"]["code"], -32600);
        }
    }

    #[tokio::test]
    async fn batch_budget_counts_json_delimiters_and_sse_framing() {
        for limit in [4, 5] {
            let mut buffer = ResponseBuffer::new(true);
            buffer.limit = limit;
            buffer.push_json(&json!(1)).unwrap();
            buffer.push_json(&json!(2)).unwrap();
            let response = buffer.into_json(StatusCode::OK);
            if limit == 5 {
                assert_eq!(read_json(response).await, json!([1, 2]));
            } else {
                assert_eq!(response.status(), StatusCode::BAD_REQUEST);
                assert_eq!(read_json(response).await["error"]["code"], -32600);
            }
        }
        let mut buffer = ResponseBuffer::new(true);
        buffer.limit = b"event: message\ndata: 1\n\n".len() * 2 - 1;
        buffer.push_sse(&json!(1)).unwrap();
        assert!(buffer.push_sse(&json!(2)).is_err());
        assert!(buffer.bytes.len() <= buffer.limit);
    }

    #[tokio::test]
    async fn evicted_session_is_lost_on_all_methods_without_idle_timeout() {
        let shared = shared();
        let id = shared.sessions.create(OutputChannel::Content).await;
        for _ in 0..super::super::session::MAX_SESSIONS {
            shared.sessions.create(OutputChannel::Content).await;
        }
        let mut headers = post_headers();
        headers.insert("mcp-session-id", id.parse().unwrap());
        for method in [Method::GET, Method::DELETE, Method::POST] {
            let response = mcp_endpoint(
                State(shared.clone()),
                method.clone(),
                Query(Default::default()),
                headers.clone(),
                Body::from(&b"{\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"id\":1}"[..]),
            )
            .await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            let body = read_json(response).await;
            assert_eq!(body["error"]["code"], -32002);
            assert_eq!(
                body["id"],
                if method == Method::POST {
                    json!(1)
                } else {
                    Value::Null
                }
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn idle_stream_releases_each_receiver_on_disconnect() {
        let (lifetime, _) = tokio::sync::watch::channel(());
        for _ in 0..64 {
            let mut body = idle_sse(lifetime.subscribe())
                .into_body()
                .into_data_stream();
            assert!(
                tokio::time::timeout(Duration::from_millis(400), body.next())
                    .await
                    .is_err()
            );
            assert_eq!(lifetime.receiver_count(), 1);
            drop(body);
            assert_eq!(lifetime.receiver_count(), 0);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn keepalive_comments_do_not_refresh_the_session() {
        let sessions = Arc::new(SessionTable::new(Some(32_000.0)));
        let id = sessions.create(OutputChannel::Content).await;
        let start = tokio::time::Instant::now();
        tokio::time::sleep(Duration::from_secs(1)).await;
        let mut body = idle_sse(sessions.subscribe(&id).await.unwrap())
            .into_body()
            .into_data_stream();
        for _ in 0..2 {
            assert_eq!(body.next().await.unwrap().unwrap(), ": keepalive\n\n");
        }
        assert!(body.next().await.is_none());
        assert_eq!(start.elapsed(), Duration::from_secs(32));
        assert!(!sessions.contains(&id).await);
    }

    #[tokio::test(start_paused = true)]
    async fn debug_response_timeout_cancels_before_running_snapshot() {
        let permit1 = DIAGNOSTICS_SLOTS.acquire().await.unwrap();
        let permit2 = DIAGNOSTICS_SLOTS.acquire().await.unwrap();
        let called = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&called);
        let response = debug_response(move || {
            flag.store(true, std::sync::atomic::Ordering::Relaxed);
            json!({"ok": true})
        })
        .await;
        assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(read_json(response).await["error"], "diagnostics timed out");
        drop(permit1);
        drop(permit2);
        assert!(!called.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[tokio::test]
    async fn established_legacy_session_validates_protocol_version_header_across_methods() {
        let shared = shared();
        let init = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-08-01",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "1.0" }
            }
        });
        // Initialization negotiation still accepts unknown version headers.
        let mut init_headers = post_headers();
        init_headers.insert("mcp-protocol-version", "2025-08-01".parse().unwrap());
        let init_resp = post(&shared, init_headers, &init).await;
        assert_eq!(init_resp.status(), StatusCode::OK);
        let session_id = init_resp
            .headers()
            .get("mcp-session-id")
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();

        // Unsupported legacy-era revision on an established session POST
        // (including JSON-RPC result responses) must be rejected with 400/-32000.
        let result_msg = json!({"jsonrpc": "2.0", "id": 2, "result": {}});
        let mut unsupported_post = post_headers();
        unsupported_post.insert("mcp-session-id", session_id.parse().unwrap());
        unsupported_post.insert("mcp-protocol-version", "2025-08-01".parse().unwrap());
        let resp = post(&shared, unsupported_post, &result_msg).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(read_json(resp).await["error"]["code"], -32000);

        // Supported legacy revision on the same established session succeeds.
        let mut supported_post = post_headers();
        supported_post.insert("mcp-session-id", session_id.parse().unwrap());
        supported_post.insert("mcp-protocol-version", "2025-03-26".parse().unwrap());
        let resp = post(&shared, supported_post, &result_msg).await;
        assert_eq!(resp.status(), StatusCode::ACCEPTED);

        // GET and DELETE also validate MCP-Protocol-Version without closing
        // the session on an unsupported header.
        let mut get_headers = HeaderMap::new();
        get_headers.insert(header::ACCEPT, "text/event-stream".parse().unwrap());
        get_headers.insert("mcp-session-id", session_id.parse().unwrap());
        get_headers.insert("mcp-protocol-version", "2025-08-01".parse().unwrap());
        let get_resp = mcp_endpoint(
            State(shared.clone()),
            Method::GET,
            Query(Default::default()),
            get_headers,
            Body::empty(),
        )
        .await;
        assert_eq!(get_resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(read_json(get_resp).await["error"]["code"], -32000);

        let mut del_headers = HeaderMap::new();
        del_headers.insert("mcp-session-id", session_id.parse().unwrap());
        del_headers.insert("mcp-protocol-version", "2025-08-01".parse().unwrap());
        let del_resp = mcp_endpoint(
            State(shared.clone()),
            Method::DELETE,
            Query(Default::default()),
            del_headers,
            Body::empty(),
        )
        .await;
        assert_eq!(del_resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(read_json(del_resp).await["error"]["code"], -32000);
        assert!(shared.sessions.contains(&session_id).await);

        // SDK 2.0.0 `SUPPORTED_PROTOCOL_VERSIONS` includes `2024-10-07`:
        // initialize echoes it back and established sessions accept its header.
        let init_2024_10_07 = json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-10-07",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "1.0" }
            }
        });
        let resp = post(&shared, post_headers(), &init_2024_10_07).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let session_2024 = resp
            .headers()
            .get("mcp-session-id")
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        assert!(std::str::from_utf8(&bytes)
            .unwrap()
            .contains(r#""protocolVersion":"2024-10-07""#));
        let mut legacy_2024_headers = post_headers();
        legacy_2024_headers.insert("mcp-session-id", session_2024.parse().unwrap());
        legacy_2024_headers.insert("mcp-protocol-version", "2024-10-07".parse().unwrap());
        let resp = post(&shared, legacy_2024_headers, &result_msg).await;
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
    }

    #[tokio::test]
    async fn duplicate_initialize_in_batch_is_rejected_before_tool_execution() {
        let mut shared = shared();
        Arc::get_mut(&mut shared).unwrap().tools = Arc::new(vec![ToolEntry {
            name: "probe",
            declaration: json!({}),
            dispatch: |_, _| {
                panic!("tool must not execute when batch contains duplicate initialize")
            },
        }]);
        let init = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "1.0" }
            }
        });
        let init_resp = post(&shared, post_headers(), &init).await;
        assert_eq!(init_resp.status(), StatusCode::OK);
        let session_id = init_resp
            .headers()
            .get("mcp-session-id")
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();

        let batch = json!([
            {
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": { "name": "probe", "arguments": {} }
            },
            {
                "jsonrpc": "2.0",
                "id": 3,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": { "name": "test", "version": "1.0" }
                }
            }
        ]);
        for version_header in [None, Some("2026-07-28")] {
            let mut headers = post_headers();
            headers.insert("mcp-session-id", session_id.parse().unwrap());
            if let Some(version) = version_header {
                headers.insert("mcp-protocol-version", version.parse().unwrap());
            }
            let resp = post(&shared, headers, &batch).await;
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
            let body = read_json(resp).await;
            assert_eq!(body["error"]["code"], -32600);
            assert_eq!(
                body["error"]["message"],
                "Invalid Request: Server already initialized"
            );
            assert_eq!(body["id"], Value::Null);
        }

        // A batch containing a valid request followed by a malformed
        // `initialize` must keep both responses in-band over SSE (matching
        // SDK 2.0.0) rather than discarding the first response behind HTTP 400.
        let malformed_batch = json!([
            { "jsonrpc": "2.0", "id": 4, "method": "ping" },
            { "jsonrpc": "2.0", "id": 5, "method": "initialize", "params": {} }
        ]);
        let mut headers = post_headers();
        headers.insert("mcp-session-id", session_id.parse().unwrap());
        let resp = post(&shared, headers, &malformed_batch).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let sse = String::from_utf8(
            axum::body::to_bytes(resp.into_body(), 1024 * 1024)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(sse.contains(r#""id":4"#) && sse.contains(r#""result":{}"#));
        assert!(sse.contains(r#""id":5"#) && sse.contains(r#""code":-32603"#));

        // An ID-less valid `initialize` on an established session (single or
        // inside a batch after a tool call) must be rejected in preflight with
        // HTTP 400 / -32600 without executing the tool.
        let idless_valid_batch = json!([
            {
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": { "name": "probe", "arguments": {} }
            },
            {
                "jsonrpc": "2.0",
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": { "name": "test", "version": "1.0" }
                }
            }
        ]);
        let mut headers = post_headers();
        headers.insert("mcp-session-id", session_id.parse().unwrap());
        let resp = post(&shared, headers, &idless_valid_batch).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(read_json(resp).await["error"]["code"], -32600);

        // An ID-less malformed `initialize` with a stale session header gets
        // 400/-32000 (matching the no-session response, never 404/-32002).
        let idless_init = json!({"jsonrpc": "2.0", "method": "initialize", "params": {}});
        let mut stale_headers = post_headers();
        stale_headers.insert("mcp-session-id", "stale-session-id".parse().unwrap());
        let resp = post(&shared, stale_headers, &idless_init).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(read_json(resp).await["error"]["code"], -32000);
    }
}
