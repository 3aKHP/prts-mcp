//! HTTP transport: Express-parity routing on `/mcp` + `/health`.
//!
//! Wire contract comes from contracts/wire/ (session lifecycle, era
//! boundary, transport edges, channel captures); every status code and body
//! shape below cites that evidence.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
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

/// SSE framing exactly as the oracle writes it: one event per message.
fn sse_payload(message: &Value) -> String {
    format!(
        "event: message\ndata: {}\n\n",
        serde_json::to_string(message).unwrap_or_default()
    )
}

fn sse_response(messages: &[Value], session_id: Option<String>) -> Response {
    let mut body = String::new();
    for m in messages {
        body.push_str(&sse_payload(m));
    }
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("text/event-stream"),
    );
    if let Some(id) = session_id {
        if let Ok(v) = header::HeaderValue::from_str(&id) {
            response.headers_mut().insert("mcp-session-id", v);
        }
    }
    response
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

fn body_id(body: &Value) -> Value {
    body.get("id").cloned().unwrap_or(Value::Null)
}

/// messages(): a single object or a batch array of messages.
fn messages_of(body: &Value) -> Vec<&Value> {
    match body {
        Value::Array(items) => items.iter().collect(),
        other => vec![other],
    }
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

async fn debug_cache(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    if !shared.debug_authorized(&headers) {
        return not_found();
    }
    json_response(StatusCode::OK, crate::diagnostics::cache_snapshot())
}

async fn debug_metrics(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    // TS order: metrics disabled and bad auth are indistinguishable 404s.
    let Some(metrics) = shared.metrics.clone() else {
        return not_found();
    };
    if !shared.debug_authorized(&headers) {
        return not_found();
    }
    let observations = shared.sessions.observations().await;
    let idle_timeout = shared.sessions.idle_timeout_ms();
    let mut snapshot = metrics.snapshot(crate::SERVER_VERSION, idle_timeout, &observations);
    let view = shared.app.snapshot();
    let config = shared.app.config();
    snapshot["data_backend"] = json!({
        "preference": if config.data_backend == crate::config::DataBackend::Sqlite { "sqlite" } else { "json" },
        "effective": view.effective_backend(),
        "fallback": config.allow_json_fallback && view.effective_backend() == "json",
        "fallback_reason": (config.allow_json_fallback && view.database.is_none()).then_some("no_validated_database"),
    });
    json_response(StatusCode::OK, snapshot)
}

async fn mcp_endpoint(
    state: State<Arc<Shared>>,
    method: Method,
    query: Query<std::collections::HashMap<String, String>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let shared = state.0.clone();
    let request_token = shared.metrics.as_ref().map(|metrics| {
        let parsed = if method == Method::POST {
            serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        metrics.begin_request(&parsed)
    });
    let response = mcp_endpoint_inner(Arc::clone(&shared), method, query, headers, body).await;
    if let (Some(metrics), Some(token)) = (shared.metrics.as_ref(), request_token) {
        metrics.finish_request(token, response.status().as_u16());
    }
    response
}

async fn mcp_endpoint_inner(
    shared: Arc<Shared>,
    method: Method,
    Query(query): Query<std::collections::HashMap<String, String>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let accept = headers.get(header::ACCEPT).and_then(|v| v.to_str().ok());
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok());
    let session_header = headers
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let modern_version_header = headers
        .get("mcp-protocol-version")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim_matches([' ', '\t']).to_string());
    let mcp_method_header = headers
        .get("mcp-method")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    if method == Method::GET {
        return handle_get(shared, accept, session_header).await;
    }
    if method == Method::DELETE {
        return handle_delete(shared, session_header).await;
    }
    if method != Method::POST {
        return transport_error(
            StatusCode::METHOD_NOT_ALLOWED,
            -32000,
            "Method not allowed.",
            Value::Null,
        );
    }

    // Guards in the observed order: media type, then accept.
    if !content_type_is_json(content_type) {
        return transport_error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            -32000,
            "Unsupported Media Type: Content-Type must be application/json",
            Value::Null,
        );
    }
    if !accept_allows_event_stream(accept) || !accept_allows_json(accept) {
        return transport_error(
            StatusCode::NOT_ACCEPTABLE,
            -32000,
            "Not Acceptable: Client must accept both application/json and text/event-stream",
            Value::Null,
        );
    }

    let body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => {
            // D-005/D-006 (approved 2026-10-11): unparseable bodies — including
            // lone UTF-16 surrogate escapes, which JS JSON.parse accepts — get
            // an explicit JSON-RPC -32700 parse error instead of the oracle's
            // Express HTML page or silent acceptance.
            return transport_error(
                StatusCode::BAD_REQUEST,
                -32700,
                &format!("Parse error: {err}"),
                Value::Null,
            );
        }
    };

    // Era classification (wire: era-boundary + supplemental probes).
    let messages = messages_of(&body);
    let any_envelope = messages
        .iter()
        .any(|m| m.is_object() && jsonrpc::has_modern_envelope(m));
    // The frozen SDK classifies revisions before 2026-07-28 as legacy,
    // including clients that send MCP-Protocol-Version on every request.
    // Mcp-Method alone does not claim a modern protocol revision.
    let header_names_modern = modern_version_header
        .as_deref()
        .is_some_and(|version| version >= super::MODERN_PROTOCOL_VERSION);

    if any_envelope {
        // Modern headers must agree with the envelope.
        if modern_version_header.is_some() && mcp_method_header.is_none() {
            return json_response(
                    StatusCode::BAD_REQUEST,
                    jsonrpc::error(
                        body_id(&body),
                        -32020,
                        &format!(
                            "Bad Request: the request headers and body disagree: the body names method {} but the required Mcp-Method header is absent",
                            jsonrpc::method_of(messages[0]).unwrap_or("")
                        ),
                        Some(json!({ "mismatch": { "header": "(missing)", "body": format!("the body names method {}", jsonrpc::method_of(messages[0]).unwrap_or("")) } })),
                    ),
                );
        }
        return handle_modern(shared, messages, query, headers).await;
    }
    if header_names_modern {
        // Modern headers without envelope must not fall back to legacy.
        return json_response(
            StatusCode::BAD_REQUEST,
            jsonrpc::error(
                body_id(&body),
                -32602,
                &format!(
                    "Invalid params: the MCP-Protocol-Version header names protocol revision {}, but the request is missing the required per-request envelope key(s): _meta",
                    modern_version_header.as_deref().unwrap_or_default()
                ),
                Some(json!({ "envelope": { "missing": ["_meta"] } })),
            ),
        );
    }
    handle_legacy_post(shared, body, session_header, query, headers).await
}

async fn handle_get(
    shared: Arc<Shared>,
    accept: Option<&str>,
    session_header: Option<String>,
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
        return transport_error(
            StatusCode::BAD_REQUEST,
            -32000,
            "Bad Request: Server not initialized",
            Value::Null,
        );
    };
    let Some(closed) = shared.sessions.subscribe(&session_id).await else {
        return transport_error(
            StatusCode::NOT_FOUND,
            -32002,
            "MCP session lost (server may have restarted for data sync). Please ask the user to disconnect and reconnect the MCP server in the client settings — typically by toggling the MCP connection off and on, or restarting the client application.",
            Value::Null,
        );
    };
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

async fn handle_delete(shared: Arc<Shared>, session_header: Option<String>) -> Response {
    let Some(session_id) = session_header else {
        return transport_error(
            StatusCode::BAD_REQUEST,
            -32000,
            "Bad Request: Server not initialized",
            Value::Null,
        );
    };
    if !shared.sessions.remove(&session_id).await {
        return transport_error(
            StatusCode::NOT_FOUND,
            -32002,
            "MCP session lost (server may have restarted for data sync). Please ask the user to disconnect and reconnect the MCP server in the client settings — typically by toggling the MCP connection off and on, or restarting the client application.",
            Value::Null,
        );
    }
    crate::log_info(&format!("Session {session_id} closed."));
    StatusCode::OK.into_response()
}

async fn handle_modern(
    shared: Arc<Shared>,
    messages: Vec<&Value>,
    query: std::collections::HashMap<String, String>,
    headers: HeaderMap,
) -> Response {
    let channel = resolve_channel(&query, &headers, shared.env_channel);
    let mut responses = Vec::new();
    let mut worst = StatusHint::Ok;
    for message in messages {
        if !message.is_object() {
            responses.push(jsonrpc::error(Value::Null, -32600, "Invalid Request", None));
            worst = worst.max(StatusHint::BadRequest);
            continue;
        }
        let dispatched =
            dispatch::handle_http_modern(message, channel, &shared.app, &shared.tools).await;
        let status = dispatched.status_hint;
        match dispatched.outcome {
            WireOutcome::Response(v) => {
                if status == StatusHint::NotFound {
                    worst = worst.max(StatusHint::NotFound);
                }
                responses.push(v);
            }
            WireOutcome::Accepted => {}
        }
    }
    if responses.is_empty() {
        return StatusCode::ACCEPTED.into_response();
    }
    let status = match worst {
        StatusHint::Ok => StatusCode::OK,
        StatusHint::BadRequest => StatusCode::BAD_REQUEST,
        StatusHint::NotFound => StatusCode::NOT_FOUND,
    };
    if responses.len() == 1 {
        json_response(status, responses.remove(0))
    } else {
        json_response(status, Value::Array(responses))
    }
}

async fn handle_legacy_post(
    shared: Arc<Shared>,
    body: Value,
    session_header: Option<String>,
    query: std::collections::HashMap<String, String>,
    headers: HeaderMap,
) -> Response {
    let env_channel = shared.env_channel;
    let channel_for = || resolve_channel(&query, &headers, env_channel);

    match session_header {
        Some(session_id) if shared.sessions.contains(&session_id).await => {
            let Some((mut state, channel)) = shared.sessions.touch(&session_id).await else {
                return transport_error(
                    StatusCode::NOT_FOUND,
                    -32002,
                    "MCP session lost (server may have restarted for data sync). Please ask the user to disconnect and reconnect the MCP server in the client settings — typically by toggling the MCP connection off and on, or restarting the client application.",
                    Value::Null,
                );
            };
            let mut responses = Vec::new();
            let mut protocol_error: Option<Response> = None;
            for message in messages_of(&body) {
                if !message.is_object() {
                    responses.push(jsonrpc::error(Value::Null, -32600, "Invalid Request", None));
                    continue;
                }
                let dispatched = dispatch::handle_http_legacy(
                    &mut state,
                    message,
                    channel,
                    &shared.app,
                    &shared.tools,
                )
                .await;
                match dispatched.status_hint {
                    StatusHint::BadRequest => {
                        // e.g. double initialize: plain JSON 400, no SSE.
                        let id = jsonrpc::request_id(message);
                        if let WireOutcome::Response(v) = dispatched.outcome {
                            let mut map = Map::new();
                            if let Some(err) = v.get("error") {
                                map.insert("jsonrpc".into(), json!("2.0"));
                                map.insert("error".into(), err.clone());
                                map.insert("id".into(), id);
                            }
                            protocol_error =
                                Some(json_response(StatusCode::BAD_REQUEST, Value::Object(map)));
                        }
                        break;
                    }
                    _ => match dispatched.outcome {
                        WireOutcome::Response(v) => responses.push(v),
                        WireOutcome::Accepted => {}
                    },
                }
            }
            if let Some(error) = protocol_error {
                return error;
            }
            shared.sessions.set_state(&session_id, state).await;
            if responses.is_empty() {
                return StatusCode::ACCEPTED.into_response();
            }
            sse_response(&responses, Some(session_id))
        }
        Some(session_id) => {
            // Unknown session: initialize may recover (strip + fresh session);
            // everything else gets the spec 404.
            let is_init = !body.is_array()
                && body.get("method").and_then(|m| m.as_str()) == Some("initialize");
            if !is_init {
                crate::log_info(&format!("Session {session_id} not found; returning 404."));
                return transport_error(
                    StatusCode::NOT_FOUND,
                    -32002,
                    "MCP session lost (server may have restarted for data sync). Please ask the user to disconnect and reconnect the MCP server in the client settings — typically by toggling the MCP connection off and on, or restarting the client application.",
                    body_id(&body),
                );
            }
            crate::log_info(&format!(
                "Session {session_id} not found; allowing re-initialization."
            ));
            run_fresh_initialize(shared, &body, channel_for()).await
        }
        None => {
            let is_init = !body.is_array()
                && body.get("method").and_then(|m| m.as_str()) == Some("initialize");
            if !is_init {
                // Fresh transport, never initialized: SDK-level 400.
                return transport_error(
                    StatusCode::BAD_REQUEST,
                    -32000,
                    "Bad Request: Server not initialized",
                    Value::Null,
                );
            }
            run_fresh_initialize(shared, &body, channel_for()).await
        }
    }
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
        WireOutcome::Response(v) => sse_response(&[v], Some(session_id)),
        WireOutcome::Accepted => StatusCode::ACCEPTED.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
