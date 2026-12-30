//! Shared message router: one code path serves HTTP (both eras) and stdio,
//! parameterized by per-connection/session state and the resolved channel.

mod envelope;

pub(super) use envelope::{
    is_legacy_initialize_payload, is_valid_jsonrpc_response, is_valid_legacy_initialize,
    validate_jsonrpc_message_union, validate_modern_jsonrpc_shape,
};
use envelope::{
    validate_legacy_initialize_payload, validate_modern_envelope, validate_pinned_modern_envelope,
    validate_stdio_listen_envelope,
};
use serde_json::{json, Value};

use super::jsonrpc;
use super::{
    ENVELOPE_CLIENT_CAPABILITIES, ENVELOPE_PROTOCOL_VERSION, LEGACY_FALLBACK_VERSION,
    LEGACY_PROTOCOL_VERSIONS, MODERN_PROTOCOL_VERSION,
};
use crate::tools::output::OutputChannel;
use crate::tools::{AppHandle, DispatchResult, ToolEntry};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SubscriptionKey<'a> {
    Str(&'a str),
    Int(i64),
}

fn subscription_key(value: &Value) -> Option<SubscriptionKey<'_>> {
    if let Some(s) = value.as_str() {
        return Some(SubscriptionKey::Str(s));
    }
    if let Some(i) = value.as_i64() {
        return (-9_007_199_254_740_991..=9_007_199_254_740_991)
            .contains(&i)
            .then_some(SubscriptionKey::Int(i));
    }
    if let Some(u) = value.as_u64() {
        return (u <= 9_007_199_254_740_991).then_some(SubscriptionKey::Int(u as i64));
    }
    value
        .as_f64()
        .filter(|n| n.is_finite() && n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0)
        .map(|n| SubscriptionKey::Int(n as i64))
}

fn subscription_id_bytes(id: &Value) -> usize {
    match id {
        Value::String(s) => s.len(),
        _ => std::mem::size_of::<i64>(),
    }
}

/// Per-connection (stdio) / per-session (HTTP legacy) protocol state.
#[derive(Default, Clone)]
pub struct ConnectionState {
    pub legacy_initialized: bool,
    pub legacy_pinned: bool,
    pub modern_established: bool,
    /// True once a non-discovery modern request pins the stdio connection to
    /// the modern codec; `server/discover` probes stay in the probe phase so
    /// subsequent invalid/unsupported envelopes still surface `-32602`/`-32022`.
    pub modern_pinned: bool,
    /// Active stdio `subscriptions/listen` request IDs preserving insertion
    /// order and verbatim wire representation, matched with JS `Map` semantics
    /// (string vs safe-integer; capped at 1,024 entries and 256 KiB total ID bytes).
    stdio_subscriptions: Vec<Value>,
    stdio_subscription_id_bytes: usize,
}

impl ConnectionState {
    pub fn has_stdio_subscriptions(&self) -> bool {
        !self.stdio_subscriptions.is_empty()
    }

    /// SDK 2.0.0 `StdioListenRouter.teardownAll`: incrementally drain active
    /// uncancelled subscriptions so graceful shutdown builds each completion
    /// frame lazily inside the bounded shutdown timer.
    pub fn drain_stdio_subscription_teardowns(&mut self) -> impl Iterator<Item = Value> + '_ {
        self.stdio_subscription_id_bytes = 0;
        let info = server_info();
        self.stdio_subscriptions.drain(..).map(move |id| {
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "resultType": "complete",
                    "_meta": {
                        SUBSCRIPTION_ID_META_KEY: id,
                        "io.modelcontextprotocol/serverInfo": info.clone()
                    }
                }
            })
        })
    }
}

const DEFAULT_MAX_SUBSCRIPTIONS: usize = 1024;
const MAX_SUBSCRIPTION_ID_BYTES: usize = 256 * 1024;
const SUBSCRIPTION_ID_META_KEY: &str = "io.modelcontextprotocol/subscriptionId";

/// What a processed message yields for the transport layer.
pub enum WireOutcome {
    /// JSON-RPC response to send (era + transport decide framing/status).
    Response(Value),
    /// Notification accepted — HTTP 202 / stdio silence.
    Accepted,
}

/// Transport-level annotations an error may carry (status codes differ by
/// era; see contracts/wire for the mapping evidence).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum StatusHint {
    Ok,
    BadRequest,
    NotFound,
}

pub struct Dispatched {
    pub outcome: WireOutcome,
    pub status_hint: StatusHint,
}

fn server_info() -> Value {
    json!({
        "name": crate::SERVER_NAME,
        "version": crate::SERVER_VERSION,
    })
}

fn initialize_result(requested: &str) -> Value {
    let negotiated = if LEGACY_PROTOCOL_VERSIONS.contains(&requested) {
        requested
    } else {
        LEGACY_FALLBACK_VERSION
    };
    json!({
        "protocolVersion": negotiated,
        "capabilities": { "tools": { "listChanged": true } },
        "serverInfo": server_info(),
    })
}

fn discover_result() -> Value {
    json!({
        "supportedVersions": [MODERN_PROTOCOL_VERSION],
        "capabilities": { "tools": { "listChanged": true } },
        "resultType": "complete",
        "ttlMs": 0,
        "cacheScope": "private",
        "_meta": { "io.modelcontextprotocol/serverInfo": server_info() },
    })
}

/// Pretty-printed Zod issue entry for invalid request parameters.
fn zod_type_issue(expected: &str, path: &[&str], received: &str) -> Value {
    let path_arr: Vec<Value> = path.iter().map(|p| json!(p)).collect();
    json!({
        "expected": expected,
        "code": "invalid_type",
        "path": path_arr,
        "message": format!("Invalid input: expected {expected}, received {received}"),
    })
}

/// Ordinary SDK request validation errors (e.g., `tools/list`, `initialize`)
/// serialize the Zod issue array directly without a method prefix.
fn format_zod_issues(issues: &[Value]) -> String {
    serde_json::to_string_pretty(issues).unwrap_or_default()
}

/// The SDK-level `Invalid tools/call request: [...]` pretty-printed zod issue
/// (only `tools/call` adds this prefix).
fn invalid_tools_call_issue(expected: &str, path: &[&str], received: &str) -> String {
    format!(
        "Invalid tools/call request: {}",
        format_zod_issues(&[zod_type_issue(expected, path, received)])
    )
}

fn js_received(value: Option<&Value>) -> &str {
    match value {
        None => "undefined",
        Some(v) => match v {
            Value::Null => "null",
            Value::Bool(_) => "boolean",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        },
    }
}

fn tools_list_result(tools: &[ToolEntry]) -> Value {
    let declarations: Vec<Value> = tools.iter().map(|t| t.declaration.clone()).collect();
    json!({ "tools": declarations })
}

fn handle_tools_list(
    id: Value,
    params: Option<&Value>,
    tools: &[ToolEntry],
    modern: bool,
) -> Dispatched {
    if let Some(cursor) = params
        .and_then(|p| p.get("cursor"))
        .filter(|c| !c.is_string())
    {
        return Dispatched {
            outcome: WireOutcome::Response(jsonrpc::error(
                id,
                -32603,
                &format_zod_issues(&[zod_type_issue(
                    "string",
                    &["params", "cursor"],
                    js_received(Some(cursor)),
                )]),
                None,
            )),
            status_hint: StatusHint::Ok,
        };
    }
    let result = tools_list_result(tools);
    Dispatched {
        outcome: WireOutcome::Response(jsonrpc::response(
            id,
            if modern {
                modernize_result(result, true)
            } else {
                result
            },
        )),
        status_hint: StatusHint::Ok,
    }
}

/// Modern-era responses carry stateless metadata (wire: modern-flow +
/// stdio-modern transcripts): `resultType: "complete"` always; tools/list and
/// discover additionally carry `ttlMs`/`cacheScope`; `_meta.serverInfo`
/// everywhere — including isError tool results (golden:
/// stage.list.modern.limit-schema-reject). Legacy responses carry none.
fn modernize_result(mut result: Value, include_cache_fields: bool) -> Value {
    if let Some(map) = result.as_object_mut() {
        map.insert("resultType".into(), json!("complete"));
        if include_cache_fields {
            map.insert("ttlMs".into(), json!(0));
            map.insert("cacheScope".into(), json!("private"));
        }
        map.insert(
            "_meta".into(),
            json!({ "io.modelcontextprotocol/serverInfo": server_info() }),
        );
    }
    result
}

/// Both eras use HTTP success for tool-call errors. Only tool outcomes
/// receive modern metadata, including outcomes with `isError` set.
async fn handle_tools_call(
    id: Value,
    params: Option<&Value>,
    channel: OutputChannel,
    app: &AppHandle,
    tools: &[ToolEntry],
    modern: bool,
) -> Dispatched {
    let respond = |body| Dispatched {
        outcome: WireOutcome::Response(body),
        status_hint: StatusHint::Ok,
    };
    let invalid = |id, message: String| respond(jsonrpc::error(id, -32602, &message, None));

    let Some(params) = params.filter(|p| p.is_object()) else {
        return invalid(
            id,
            invalid_tools_call_issue("object", &["params"], js_received(params)),
        );
    };
    let name = params.get("name");
    let Some(name) = name.and_then(Value::as_str) else {
        return invalid(
            id,
            invalid_tools_call_issue("string", &["params", "name"], js_received(name)),
        );
    };
    // Absent arguments use defaults. An explicit non-record is invalid.
    // Borrow the object so worker admission owns the single clone.
    let empty = Value::Object(serde_json::Map::new());
    let arguments = match params.get("arguments") {
        None => &empty,
        Some(v) if v.is_object() => v,
        Some(v) => {
            return invalid(
                id,
                invalid_tools_call_issue("record", &["params", "arguments"], js_received(Some(v))),
            );
        }
    };
    // Legacy 2025-11-25 `TaskAugmentedRequestParamsSchema` validates optional
    // `params.task` (`{ ttl?: number }`); modern 2026-07-28 deleted `task`.
    if !modern {
        if let Some(task) = params.get("task") {
            let Some(obj) = task.as_object() else {
                return invalid(
                    id,
                    invalid_tools_call_issue(
                        "object",
                        &["params", "task"],
                        js_received(Some(task)),
                    ),
                );
            };
            if let Some(ttl) = obj.get("ttl").filter(|v| !v.is_number()) {
                return invalid(
                    id,
                    invalid_tools_call_issue(
                        "number",
                        &["params", "task", "ttl"],
                        js_received(Some(ttl)),
                    ),
                );
            }
        }
    }
    // SDK 2.0.0 `_invokeInputRequiredCapableHandler`: reject non-string
    // `params.requestState` with `-32602` (`data.reason: "invalid_request_state"`)
    // in both protocol eras before resolving or executing the tool.
    if params.get("requestState").is_some_and(|v| !v.is_string()) {
        return respond(jsonrpc::error(
            id,
            -32602,
            "Invalid or expired requestState",
            Some(json!({ "reason": "invalid_request_state" })),
        ));
    }
    let Some(tool) = tools.iter().find(|t| t.name == name) else {
        return invalid(id, format!("Tool {name} not found"));
    };
    match (tool.dispatch)(app, arguments).await {
        DispatchResult::Outcome(outcome) => {
            let rendered = outcome.into_result(channel);
            let result = if modern {
                modernize_result(rendered, false)
            } else {
                rendered
            };
            respond(jsonrpc::response(id, result))
        }
        DispatchResult::RpcError(code, message) => {
            respond(jsonrpc::error(id, code, &message, None))
        }
    }
}

/// Handle one already-classified legacy message on an established connection.
async fn handle_legacy_message(
    state: &mut ConnectionState,
    message: &Value,
    channel: OutputChannel,
    app: &AppHandle,
    tools: &[ToolEntry],
) -> Dispatched {
    // Valid client-sent JSON-RPC responses (including SDK 2.0.0 ID-less error
    // responses) are accepted without triggering request validation or replies.
    if is_valid_jsonrpc_response(message) {
        return Dispatched {
            outcome: WireOutcome::Accepted,
            status_hint: StatusHint::Ok,
        };
    }
    if let Err(error) = validate_modern_jsonrpc_shape(message) {
        return Dispatched {
            outcome: WireOutcome::Response(error),
            status_hint: StatusHint::BadRequest,
        };
    }
    // JSON-RPC notifications (no `id` field) must never execute request
    // handlers or emit unsolicited responses, including inside mixed batches.
    if jsonrpc::is_notification(message) {
        return Dispatched {
            outcome: WireOutcome::Accepted,
            status_hint: StatusHint::Ok,
        };
    }
    let id = jsonrpc::request_id(message);
    let method = jsonrpc::method_of(message).unwrap_or("");
    let params = jsonrpc::params_of(message);

    match method {
        // A bare ping must not re-enable legacy methods on modern-only stdio.
        "ping" if state.legacy_initialized || !state.modern_established => Dispatched {
            outcome: WireOutcome::Response(jsonrpc::response(id, json!({}))),
            status_hint: StatusHint::Ok,
        },
        "initialize" => {
            if let Err(err_msg) = validate_legacy_initialize_payload(message) {
                return Dispatched {
                    outcome: WireOutcome::Response(jsonrpc::error(id, -32603, &err_msg, None)),
                    status_hint: StatusHint::Ok,
                };
            }
            if state.legacy_initialized {
                return Dispatched {
                    outcome: WireOutcome::Response(jsonrpc::error(
                        id,
                        -32600,
                        "Invalid Request: Server already initialized",
                        None,
                    )),
                    status_hint: StatusHint::BadRequest,
                };
            }
            state.legacy_initialized = true;
            state.legacy_pinned = true;
            let requested = params
                .and_then(|p| p.get("protocolVersion"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            Dispatched {
                outcome: WireOutcome::Response(jsonrpc::response(id, initialize_result(requested))),
                status_hint: StatusHint::Ok,
            }
        }
        "tools/list" => handle_tools_list(id, params, tools, false),
        "tools/call" => handle_tools_call(id, params, channel, app, tools, false).await,
        _ => Dispatched {
            outcome: WireOutcome::Response(jsonrpc::error(id, -32601, "Method not found", None)),
            status_hint: StatusHint::NotFound,
        },
    }
}

pub(super) const REQUIRED_META: [&str; 2] =
    [ENVELOPE_PROTOCOL_VERSION, ENVELOPE_CLIENT_CAPABILITIES];

fn unsupported_version(message: &Value, version: &str) -> Value {
    jsonrpc::error(
        jsonrpc::request_id(message),
        -32022,
        &format!("Unsupported protocol version: {version}"),
        Some(json!({ "supported": [MODERN_PROTOCOL_VERSION], "requested": version })),
    )
}

/// SDK 2.0.0 `modernOnlyStrictRejection`: omit `requested` and report that no
/// version was named when a rejected legacy handshake has no string
/// `params.protocolVersion`.
fn unsupported_version_optional(message: &Value, version: Option<&str>) -> Value {
    match version {
        Some(version) => unsupported_version(message, version),
        None => jsonrpc::error(
            jsonrpc::request_id(message),
            -32022,
            "Unsupported protocol version: the request did not name a protocol version",
            Some(json!({ "supported": [MODERN_PROTOCOL_VERSION] })),
        ),
    }
}

/// HTTP routing headers apply to every message in the request body.
pub(super) struct ModernHeaders<'a> {
    pub version: Option<&'a str>,
    pub method: Option<&'a str>,
    pub name: Option<&'a str>,
    pub duplicate_name: bool,
}

/// Structural JSON-RPC notification predicate matching SDK 2.0.0: any message
/// object carrying a string `method` and no `id` field.
pub(super) fn is_http_notification(message: &Value) -> bool {
    jsonrpc::is_notification(message) && jsonrpc::method_of(message).is_some()
}

fn header_mismatch(message: &Value, header: &str, body: String) -> Value {
    jsonrpc::error(
        jsonrpc::request_id(message),
        -32020,
        &format!("Bad Request: the request headers and body disagree: {body}"),
        Some(json!({"mismatch": {"header":header,"body":body}})),
    )
}

/// SDK 2.0.0 `classifyOpeningMessage`: any `initialize` message (request or
/// notification) without a valid modern envelope claim is classified as legacy.
fn is_legacy_initialize_message(message: &Value) -> bool {
    jsonrpc::method_of(message) == Some("initialize")
        && !matches!(validate_modern_envelope(message), Ok(v) if v >= MODERN_PROTOCOL_VERSION)
}

/// SDK 2.0.0 `classifyRequestBody`: an `initialize` request without a valid
/// modern envelope claim (valid `_meta` naming revision >= 2026-07-28) is
/// classified as a legacy handshake rather than a modern request.
pub(super) fn is_legacy_initialize_request(message: &Value) -> bool {
    !jsonrpc::is_notification(message) && is_legacy_initialize_message(message)
}

/// SDK 2.0.0 `classifyRequestBody`: an `initialize` request without a valid
/// modern envelope claim is classified as a legacy handshake; if sent with a
/// modern `MCP-Protocol-Version` header, return `-32020` naming that version
/// regardless of `Mcp-Method`.
pub(super) fn initialize_modern_header_mismatch(
    message: &Value,
    headers: Option<&ModernHeaders<'_>>,
) -> Option<Value> {
    if !is_legacy_initialize_request(message) {
        return None;
    }
    let header_version = headers
        .and_then(|h| h.version)
        .filter(|&v| v >= MODERN_PROTOCOL_VERSION)?;
    Some(header_mismatch(
        message,
        header_version,
        "an initialize request (legacy handshake) was sent with a modern MCP-Protocol-Version header"
            .into(),
    ))
}

fn validate_modern_routing(
    message: &Value,
    version: &str,
    headers: Option<&ModernHeaders<'_>>,
) -> Result<(), Value> {
    let method = jsonrpc::method_of(message).unwrap_or("");
    let is_notification = jsonrpc::is_notification(message);
    let mismatch = |header: &str, body: String| header_mismatch(message, header, body);
    if let Some(header) = headers.and_then(|h| h.version).filter(|&v| v != version) {
        let subject = if is_notification {
            "the notification envelope"
        } else {
            "the body envelope"
        };
        return Err(mismatch(
            header,
            format!(
                "{subject} names protocol version {version} but the MCP-Protocol-Version header names {header}"
            ),
        ));
    }
    // SDK 2.0.0 `classifyNotificationBody`: only cross-check `Mcp-Method` on
    // notifications when the claimed revision is modern; pre-2026 notifications
    // must still reach `-32022` (unsupported revision).
    if !is_notification || version >= MODERN_PROTOCOL_VERSION {
        if let Some(header) = headers.and_then(|h| h.method).filter(|&v| v != method) {
            let subject = if is_notification {
                "the notification body"
            } else {
                "the body"
            };
            return Err(mismatch(
                header,
                format!("{subject} names method {method} but the Mcp-Method header names {header}"),
            ));
        }
    }
    if version != MODERN_PROTOCOL_VERSION {
        return Err(unsupported_version(message, version));
    }
    Ok(())
}

fn validate_modern_request(
    message: &Value,
    headers: Option<&ModernHeaders<'_>>,
) -> Result<(), Value> {
    validate_modern_jsonrpc_shape(message)?;
    if let Some(error) = initialize_modern_header_mismatch(message, headers) {
        return Err(error);
    }
    let method = jsonrpc::method_of(message).unwrap_or("");
    let version = validate_modern_envelope(message)?;
    validate_modern_routing(message, version, headers)?;
    let Some(headers) = headers.filter(|_| !jsonrpc::is_notification(message)) else {
        return Ok(());
    };
    let mismatch = |header: &str, body: String| header_mismatch(message, header, body);
    if headers.method.is_none() {
        return Err(mismatch(
            "(missing)",
            format!("the body names method {method} but the required Mcp-Method header is absent"),
        ));
    }
    let field = match method {
        "tools/call" | "prompts/get" => Some("name"),
        "resources/read" => Some("uri"),
        _ => None,
    };
    let Some(field) = field else {
        if headers.duplicate_name {
            return Err(mismatch(
                headers.name.unwrap_or(""),
                "duplicate Mcp-Name headers are not permitted".into(),
            ));
        }
        return Ok(());
    };
    let name = jsonrpc::params_of(message)
        .and_then(|p| p.get(field))
        .and_then(Value::as_str);
    let Some(header) = headers.name else {
        if let Some(name) = name {
            return Err(mismatch(
                "(missing)",
                format!(
                    r#"the body carries params.{field}="{name}" but the required Mcp-Name header is absent"#
                ),
            ));
        }
        return Ok(());
    };
    let decoded = decode_mcp_name(header).ok_or_else(|| {
        mismatch(
            header,
            "the Mcp-Name header carries an invalid Base64 sentinel value".into(),
        )
    })?;
    if let Some(name) = name.filter(|&name| name != decoded) {
        return Err(mismatch(
            header,
            format!(
                r#"the body carries params.{field}="{name}" but the Mcp-Name header names "{decoded}""#
            ),
        ));
    }
    if headers.duplicate_name {
        return Err(mismatch(
            header,
            "duplicate Mcp-Name headers are not permitted".into(),
        ));
    }
    Ok(())
}

fn decode_mcp_name(header: &str) -> Option<String> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    match header
        .strip_prefix("=?base64?")
        .and_then(|v| v.strip_suffix("?="))
    {
        Some(encoded) => String::from_utf8(STANDARD.decode(encoded).ok()?)
            .ok()
            .map(|decoded| {
                decoded
                    .strip_prefix('\u{FEFF}')
                    .unwrap_or(&decoded)
                    .to_owned()
            }),
        None => Some(header.to_owned()),
    }
}

/// Dispatch only after validating the envelope and any transport headers.
async fn handle_modern_message(
    message: &Value,
    channel: OutputChannel,
    app: &AppHandle,
    tools: &[ToolEntry],
) -> Dispatched {
    let id = jsonrpc::request_id(message);
    let method = jsonrpc::method_of(message).unwrap_or("");
    let params = jsonrpc::params_of(message);
    match method {
        _ if jsonrpc::is_notification(message) => Dispatched {
            outcome: WireOutcome::Accepted,
            status_hint: StatusHint::Ok,
        },
        "server/discover" => Dispatched {
            outcome: WireOutcome::Response(jsonrpc::response(id, discover_result())),
            status_hint: StatusHint::Ok,
        },
        "initialize" => Dispatched {
            // Modern has no initialize; the oracle answers 404 + -32601.
            outcome: WireOutcome::Response(jsonrpc::error(id, -32601, "Method not found", None)),
            status_hint: StatusHint::NotFound,
        },
        "tools/list" => handle_tools_list(id, params, tools, true),
        "tools/call" => handle_tools_call(id, params, channel, app, tools, true).await,
        _ => Dispatched {
            outcome: WireOutcome::Response(jsonrpc::error(id, -32601, "Method not found", None)),
            status_hint: StatusHint::NotFound,
        },
    }
}

/// SDK 2.0.0 `StdioListenRouter.serve`: validate `params.notifications`
/// (`SubscriptionFilterSchema`), narrow against advertised capabilities
/// (`tools.listChanged: true`), register the subscription, and return
/// `notifications/subscriptions/acknowledged` stamped with `subscriptionId`.
fn serve_stdio_listen(state: &mut ConnectionState, message: &Value) -> Value {
    let version = match validate_stdio_listen_envelope(message) {
        Ok(v) => v,
        Err(error) => return error,
    };
    if version != MODERN_PROTOCOL_VERSION {
        return unsupported_version(message, version);
    }
    let id = jsonrpc::request_id(message);
    // SDK 2.0.0 `StdioListenRouter.serve` checks capacity unconditionally
    // before filter validation or insertion (even for a reused ID).
    if state.stdio_subscriptions.len() >= DEFAULT_MAX_SUBSCRIPTIONS {
        return jsonrpc::error(id, -32603, "Subscription limit reached", None);
    }
    let Some(filter) = message
        .pointer("/params/notifications")
        .and_then(Value::as_object)
    else {
        return jsonrpc::error(
            id,
            -32602,
            "Invalid params: 'notifications' is required and must be a valid SubscriptionFilter",
            None,
        );
    };
    let valid_bool = |key: &str| filter.get(key).is_none_or(Value::is_boolean);
    let valid_uris = filter.get("resourceSubscriptions").is_none_or(|v| {
        v.as_array()
            .is_some_and(|arr| arr.iter().all(Value::is_string))
    });
    if !(valid_bool("toolsListChanged")
        && valid_bool("promptsListChanged")
        && valid_bool("resourcesListChanged")
        && valid_uris)
    {
        return jsonrpc::error(
            id,
            -32602,
            "Invalid params: 'notifications' is required and must be a valid SubscriptionFilter",
            None,
        );
    }
    // Narrow to advertised capabilities (`capabilities.tools.listChanged: true`).
    let mut honored = serde_json::Map::new();
    if filter.get("toolsListChanged").and_then(Value::as_bool) == Some(true) {
        honored.insert("toolsListChanged".into(), json!(true));
    }
    if let Some(key) = subscription_key(&id) {
        let new_bytes = subscription_id_bytes(&id);
        if let Some(entry) = state
            .stdio_subscriptions
            .iter_mut()
            .find(|existing| subscription_key(existing) == Some(key))
        {
            let old_bytes = subscription_id_bytes(entry);
            let next_bytes = state
                .stdio_subscription_id_bytes
                .saturating_sub(old_bytes)
                .saturating_add(new_bytes);
            if next_bytes > MAX_SUBSCRIPTION_ID_BYTES {
                return jsonrpc::error(id, -32603, "Subscription limit reached", None);
            }
            state.stdio_subscription_id_bytes = next_bytes;
            *entry = id.clone();
        } else {
            let next_bytes = state.stdio_subscription_id_bytes.saturating_add(new_bytes);
            if next_bytes > MAX_SUBSCRIPTION_ID_BYTES {
                return jsonrpc::error(id, -32603, "Subscription limit reached", None);
            }
            state.stdio_subscription_id_bytes = next_bytes;
            state.stdio_subscriptions.push(id.clone());
        }
    }
    json!({
        "jsonrpc": "2.0",
        "method": "notifications/subscriptions/acknowledged",
        "params": {
            "notifications": Value::Object(honored),
            "_meta": {
                SUBSCRIPTION_ID_META_KEY: id
            }
        }
    })
}

/// Entry point for stdio: one line = one message; era follows the observed
/// rules (modern envelope works on a legacy connection; a legacy initialize
/// after modern is established is rejected with -32022).
pub async fn handle_stdio_message(
    state: &mut ConnectionState,
    message: &Value,
    channel: OutputChannel,
    app: &AppHandle,
    tools: &[ToolEntry],
) -> Option<Value> {
    if validate_modern_jsonrpc_shape(message).is_err() {
        // SDK 2.0.0 `ReadBuffer.deserializeMessage` validates shared JSON-RPC
        // fields (request ID, `jsonrpc`, `method`, allowed keys, object
        // `params`/`params._meta`, `progressToken`, `related-task`) before
        // era selection, and `StdioServerTransport` stays silent on failure.
        return None;
    }
    // Pinned modern connection (`state.phase === "pinned"` && `era === "modern"`).
    if state.modern_pinned {
        if is_legacy_initialize_request(message) {
            let requested = message
                .get("params")
                .and_then(|p| p.get("protocolVersion"))
                .and_then(|v| v.as_str());
            return Some(unsupported_version_optional(message, requested));
        }
        if jsonrpc::is_notification(message) {
            if jsonrpc::method_of(message) == Some("notifications/cancelled") {
                if let Some(key) = message
                    .pointer("/params/requestId")
                    .and_then(subscription_key)
                {
                    let mut removed_bytes = 0usize;
                    state.stdio_subscriptions.retain(|existing| {
                        if subscription_key(existing) == Some(key) {
                            removed_bytes =
                                removed_bytes.saturating_add(subscription_id_bytes(existing));
                            false
                        } else {
                            true
                        }
                    });
                    state.stdio_subscription_id_bytes = state
                        .stdio_subscription_id_bytes
                        .saturating_sub(removed_bytes);
                }
            }
            return None;
        }
        // SDK 2.0.0: on a pinned modern stdio connection, `subscriptions/listen`
        // runs entry-level `tryServeListen` (envelope + revision + filter check
        // and acknowledgment), supported modern methods (`server/discover`,
        // `tools/list`, `tools/call`) run the pinned codec's
        // `checkInboundEnvelope` (schema check without re-running opening
        // revision negotiation), and unsupported methods (`ping`, etc.) resolve
        // to `-32601` first.
        match jsonrpc::method_of(message) {
            Some("subscriptions/listen") => {
                return Some(serve_stdio_listen(state, message));
            }
            Some("server/discover" | "tools/list" | "tools/call") => {
                if let Err(error) = validate_pinned_modern_envelope(message) {
                    return Some(error);
                }
            }
            _ => {
                return Some(jsonrpc::error(
                    jsonrpc::request_id(message),
                    -32601,
                    "Method not found",
                    None,
                ));
            }
        }
        let dispatched = handle_modern_message(message, channel, app, tools).await;
        return match dispatched.outcome {
            WireOutcome::Response(v) => Some(v),
            WireOutcome::Accepted => None,
        };
    }
    // Pinned legacy connection (`state.phase === "pinned"` && `era === "legacy"`).
    if state.legacy_pinned || state.legacy_initialized {
        if jsonrpc::is_notification(message) {
            return None;
        }
        let dispatched = handle_legacy_message(state, message, channel, app, tools).await;
        return match dispatched.outcome {
            WireOutcome::Response(v) => Some(v),
            WireOutcome::Accepted => None,
        };
    }
    // Opening or `server/discover` probe phase: classify each message like
    // SDK 2.0.0 `classifyOpeningMessage`.
    if jsonrpc::has_modern_envelope(message) && !is_legacy_initialize_message(message) {
        if let Err(error) = validate_modern_request(message, None) {
            return (!jsonrpc::is_notification(message)).then_some(error);
        }
        if !jsonrpc::is_notification(message)
            && jsonrpc::method_of(message) == Some("server/discover")
        {
            state.modern_established = true;
            let dispatched = handle_modern_message(message, channel, app, tools).await;
            return match dispatched.outcome {
                WireOutcome::Response(v) => Some(v),
                WireOutcome::Accepted => None,
            };
        }
        if state.modern_established && jsonrpc::is_notification(message) {
            // Modern notifications during the discovery probe stay in probe phase.
            return None;
        }
        state.modern_established = true;
        state.modern_pinned = true;
        if jsonrpc::is_notification(message) {
            return None;
        }
        if jsonrpc::method_of(message) == Some("subscriptions/listen") {
            return Some(serve_stdio_listen(state, message));
        }
        let dispatched = handle_modern_message(message, channel, app, tools).await;
        return match dispatched.outcome {
            WireOutcome::Response(v) => Some(v),
            WireOutcome::Accepted => None,
        };
    }
    // Legacy message during opening or probe discards any probe and pins legacy
    // (including for notifications or non-initialize requests like bare `ping`).
    state.modern_established = false;
    state.legacy_pinned = true;
    if jsonrpc::is_notification(message) {
        return None;
    }
    let dispatched = handle_legacy_message(state, message, channel, app, tools).await;
    match dispatched.outcome {
        WireOutcome::Response(v) => Some(v),
        WireOutcome::Accepted => None,
    }
}

/// Legacy HTTP entry point on a live session.
pub async fn handle_http_legacy(
    state: &mut ConnectionState,
    message: &Value,
    channel: OutputChannel,
    app: &AppHandle,
    tools: &[ToolEntry],
) -> Dispatched {
    handle_legacy_message(state, message, channel, app, tools).await
}

/// Modern HTTP entry point (stateless).
pub async fn handle_http_modern(
    message: &Value,
    channel: OutputChannel,
    app: &AppHandle,
    tools: &[ToolEntry],
) -> Dispatched {
    handle_http_modern_with_headers(message, channel, app, tools, None).await
}

pub(super) async fn handle_http_modern_with_headers(
    message: &Value,
    channel: OutputChannel,
    app: &AppHandle,
    tools: &[ToolEntry],
    headers: Option<&ModernHeaders<'_>>,
) -> Dispatched {
    let validation = if is_http_notification(message) {
        envelope::notification_version(message, headers.and_then(|h| h.version))
            .and_then(|version| validate_modern_routing(message, version, headers))
    } else {
        validate_modern_request(message, headers)
    };
    if let Err(error) = validation {
        return Dispatched {
            outcome: WireOutcome::Response(error),
            status_hint: StatusHint::BadRequest,
        };
    }
    handle_modern_message(message, channel, app, tools).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::ENVELOPE_CLIENT_INFO;

    fn request(meta: Value) -> Value {
        json!({"jsonrpc":"2.0", "id":7, "method":"tools/list", "params":{"_meta":meta}})
    }

    #[test]
    fn envelope_requires_capabilities_before_checking_present_fields() {
        let meta = json!({ ENVELOPE_PROTOCOL_VERSION: MODERN_PROTOCOL_VERSION, ENVELOPE_CLIENT_CAPABILITIES: {} });
        assert!(validate_modern_request(&request(meta.clone()), None).is_ok());
        let mut partial = json!({ ENVELOPE_PROTOCOL_VERSION: 12, ENVELOPE_CLIENT_INFO: null });
        let error = validate_modern_envelope(&request(partial.clone())).unwrap_err();
        assert_eq!(
            error["error"]["data"]["envelope"],
            json!({"key": ENVELOPE_CLIENT_CAPABILITIES, "problem":"missing"})
        );
        partial[ENVELOPE_CLIENT_CAPABILITIES] = json!({});
        let error = validate_modern_envelope(&request(partial)).unwrap_err();
        assert_eq!(
            error["error"]["data"]["envelope"]["key"],
            ENVELOPE_PROTOCOL_VERSION
        );
        for (field, value, expected) in [
            (
                ENVELOPE_CLIENT_CAPABILITIES,
                json!([]),
                ENVELOPE_CLIENT_CAPABILITIES,
            ),
            (ENVELOPE_CLIENT_INFO, json!(false), ENVELOPE_CLIENT_INFO),
            (
                ENVELOPE_CLIENT_INFO,
                json!({}),
                "io.modelcontextprotocol/clientInfo.name",
            ),
            (
                ENVELOPE_CLIENT_INFO,
                json!({"name":"test","version":1}),
                "io.modelcontextprotocol/clientInfo.version",
            ),
        ] {
            let mut invalid = meta.clone();
            invalid[field] = value;
            let error = validate_modern_envelope(&request(invalid)).unwrap_err();
            assert_eq!(error["error"]["code"], -32602);
            assert_eq!(error["error"]["data"]["envelope"]["key"], expected);
        }
    }

    #[test]
    fn modern_request_checks_known_metadata_but_allows_extensions() {
        let valid = json!({
            ENVELOPE_PROTOCOL_VERSION: MODERN_PROTOCOL_VERSION,
            ENVELOPE_CLIENT_INFO: {"name":"test","version":"1","icons":[{"src":"icon","sizes":["32x32"],"theme":"dark"}]},
            ENVELOPE_CLIENT_CAPABILITIES: {
                "experimental":{"x":{"option":true}}, "sampling":{"tools":{}, "context":{}},
                "elicitation":{"form":{"applyDefaults":false},"url":{}},
                "roots":{"listChanged":true}, "extensions":{"example":{}}, "future":null
            },
            "io.modelcontextprotocol/logLevel":"notice", "progressToken":9007199254740991_i64, "custom":true
        });
        assert!(validate_modern_envelope(&request(valid.clone())).is_ok());
        for (field, value, suffix) in [
            (
                ENVELOPE_CLIENT_CAPABILITIES,
                json!({"experimental":{"x":1}}),
                ".experimental.x",
            ),
            (
                ENVELOPE_CLIENT_CAPABILITIES,
                json!({"sampling":{"context":false}}),
                ".sampling.context",
            ),
            (
                ENVELOPE_CLIENT_CAPABILITIES,
                json!({"sampling":{"tools":null}}),
                ".sampling.tools",
            ),
            (
                ENVELOPE_CLIENT_CAPABILITIES,
                json!({"elicitation":{"url":[]}}),
                ".elicitation.url",
            ),
            (
                ENVELOPE_CLIENT_CAPABILITIES,
                json!({"elicitation":{"form":{"applyDefaults":1}}}),
                ".elicitation.form.applyDefaults",
            ),
            (
                ENVELOPE_CLIENT_CAPABILITIES,
                json!({"roots":null}),
                ".roots",
            ),
            (
                ENVELOPE_CLIENT_CAPABILITIES,
                json!({"extensions":{"x":false}}),
                ".extensions.x",
            ),
            (
                ENVELOPE_CLIENT_INFO,
                json!({"name":"test","version":"1","icons":[{"src":"x","sizes":[false]}]}),
                ".icons.0.sizes.0",
            ),
            (
                ENVELOPE_CLIENT_INFO,
                json!({"name":"test","version":"1","websiteUrl":false}),
                ".websiteUrl",
            ),
            ("io.modelcontextprotocol/logLevel", json!("verbose"), ""),
        ] {
            let mut meta = valid.clone();
            meta[field] = value;
            let error = validate_modern_envelope(&request(meta)).unwrap_err();
            assert_eq!(error["error"]["code"], -32602);
            assert_eq!(
                error["error"]["data"]["envelope"]["key"],
                format!("{field}{suffix}")
            );
        }
        // Shared RequestMetaSchema fields fail at the JSON-RPC boundary (-32600).
        for (field, value) in [
            ("progressToken", json!(false)),
            ("progressToken", json!(0.5)),
            ("progressToken", json!(9007199254740992_i64)),
            ("io.modelcontextprotocol/related-task", json!(false)),
            ("io.modelcontextprotocol/related-task", json!({})),
            (
                "io.modelcontextprotocol/related-task",
                json!({"taskId": 123}),
            ),
        ] {
            let mut meta = valid.clone();
            meta[field] = value;
            let error = validate_modern_envelope(&request(meta)).unwrap_err();
            assert_eq!(error["error"]["code"], -32600, "{field}: {error}");
            assert_eq!(error["id"], 7);
        }
        // Invalid outer JSON-RPC version, missing string method, or unexpected
        // top-level keys (such as `result`/`error`) must fail with -32600.
        let mut wrong_version = request(valid.clone());
        wrong_version["jsonrpc"] = json!("1.0");
        let err = validate_modern_envelope(&wrong_version).unwrap_err();
        assert_eq!(err["error"]["code"], -32600);
        assert_eq!(err["id"], 7);

        let mut with_result = request(valid.clone());
        with_result["result"] = json!({});
        let err = validate_modern_envelope(&with_result).unwrap_err();
        assert_eq!(err["error"]["code"], -32600);
        assert_eq!(err["id"], 7);

        let mut related_ok = valid.clone();
        related_ok["io.modelcontextprotocol/related-task"] = json!({"taskId": "task-1"});
        assert_eq!(
            validate_modern_envelope(&request(related_ok)).unwrap(),
            MODERN_PROTOCOL_VERSION
        );
    }

    #[tokio::test]
    async fn invalid_modern_ids_cannot_dispatch_or_establish_stdio() {
        let app = AppHandle::from_config(&crate::config::RuntimeConfig::from_lookup(|_| None));
        let mut state = ConnectionState::default();
        let tools = [ToolEntry {
            name: "test",
            declaration: json!({}),
            dispatch: |_, _| panic!("invalid id invoked a tool"),
        }];
        let mut call = request(json!({
            ENVELOPE_PROTOCOL_VERSION: MODERN_PROTOCOL_VERSION,
            ENVELOPE_CLIENT_CAPABILITIES: {}
        }));
        call["method"] = json!("tools/call");
        call["params"]["name"] = json!("test");
        for id in [
            Value::Null,
            json!(true),
            json!([]),
            json!({}),
            json!(1.5),
            json!(9_007_199_254_740_992_i64),
            json!(-9_007_199_254_740_992_i64),
        ] {
            call["id"] = id;
            let reply =
                handle_stdio_message(&mut state, &call, OutputChannel::Content, &app, &tools).await;
            assert!(
                reply.is_none(),
                "SDK 2.0.0 stdio stays silent on invalid JSON-RPC request IDs: {reply:?}"
            );
            assert!(!state.modern_established);
        }
        let init = json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "test-client", "version": "1.0.0" }
            }
        });
        let reply = handle_stdio_message(&mut state, &init, OutputChannel::Content, &app, &tools)
            .await
            .unwrap();
        assert_eq!(reply["result"]["protocolVersion"], "2025-03-26");
    }

    #[tokio::test]
    async fn malformed_opening_requests_do_not_establish_modern_stdio() {
        let app = AppHandle::from_config(&crate::config::RuntimeConfig::from_lookup(|_| None));
        let mut state = ConnectionState::default();
        let invalid_roots = request(json!({
            ENVELOPE_PROTOCOL_VERSION: MODERN_PROTOCOL_VERSION,
            ENVELOPE_CLIENT_CAPABILITIES: {"roots":{"listChanged":"yes"}}
        }));
        let reply = handle_stdio_message(
            &mut state,
            &invalid_roots,
            OutputChannel::Content,
            &app,
            &[],
        )
        .await
        .unwrap();
        assert_eq!(reply["error"]["code"], -32602);
        assert_eq!(
            reply["error"]["data"]["envelope"],
            json!({
                "key":"io.modelcontextprotocol/clientCapabilities.roots.listChanged",
                "problem":"Invalid input: expected boolean, received string"
            })
        );
        assert!(!state.modern_established);
        for value in [
            json!(null),
            json!([]),
            json!(false),
            json!(42),
            json!("bad"),
        ] {
            let reply = handle_stdio_message(
                &mut state,
                &request(value),
                OutputChannel::Content,
                &app,
                &[],
            )
            .await;
            assert!(
                reply.is_none(),
                "SDK 2.0.0 stdio stays silent on non-object params._meta: {reply:?}"
            );
            assert!(!state.modern_established);
        }
        for version in [
            json!(null),
            json!(false),
            json!(42),
            json!([]),
            json!({}),
            json!("1999-01-01"),
        ] {
            let mut message = request(
                json!({ ENVELOPE_PROTOCOL_VERSION: version, ENVELOPE_CLIENT_CAPABILITIES: {} }),
            );
            let error =
                handle_stdio_message(&mut state, &message, OutputChannel::Content, &app, &[])
                    .await
                    .unwrap();
            if version.is_string() {
                assert_eq!(error["error"]["code"], -32022);
            } else {
                assert_eq!(error["error"]["code"], -32602);
                assert_eq!(
                    error["error"]["data"]["envelope"],
                    json!({"key":ENVELOPE_PROTOCOL_VERSION,
                    "problem":format!("Invalid input: expected string, received {}", js_received(Some(&version)))})
                );
            }
            message.as_object_mut().unwrap().remove("id");
            assert!(
                handle_stdio_message(&mut state, &message, OutputChannel::Content, &app, &[])
                    .await
                    .is_none()
            );
            assert!(!state.modern_established);
        }
        let init = json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "test-client", "version": "1.0.0" }
            }
        });
        let reply = handle_stdio_message(&mut state, &init, OutputChannel::Content, &app, &[])
            .await
            .unwrap();
        assert_eq!(reply["result"]["protocolVersion"], "2025-03-26");

        // Once legacy initialize has succeeded, subsequent stdio messages
        // carrying modern `_meta` fields (including non-modern logLevel values)
        // stay on the negotiated legacy codec instead of failing modern validation.
        let after_legacy = request(json!({
            ENVELOPE_PROTOCOL_VERSION: MODERN_PROTOCOL_VERSION,
            ENVELOPE_CLIENT_CAPABILITIES: {},
            "io.modelcontextprotocol/logLevel": "warn"
        }));
        let listed =
            handle_stdio_message(&mut state, &after_legacy, OutputChannel::Content, &app, &[])
                .await
                .unwrap();
        assert!(
            listed.get("result").is_some(),
            "expected legacy tools/list result: {listed}"
        );

        // Shared JSON-RPC RequestMetaSchema validation still runs before era
        // selection, so an invalid `progressToken` never dispatches a tool even
        // on an established legacy stdio connection.
        let tools = vec![ToolEntry {
            name: "test",
            declaration: json!({}),
            dispatch: |_, _| panic!("malformed progressToken must not invoke tool handler"),
        }];
        let mut bad_progress = request(json!({
            ENVELOPE_PROTOCOL_VERSION: MODERN_PROTOCOL_VERSION,
            "progressToken": false
        }));
        bad_progress["method"] = json!("tools/call");
        bad_progress["params"]["name"] = json!("test");
        assert!(handle_stdio_message(
            &mut state,
            &bad_progress,
            OutputChannel::Content,
            &app,
            &tools
        )
        .await
        .is_none());
    }

    #[tokio::test]
    async fn legacy_http_rejects_malformed_notification_frames() {
        let app = AppHandle::from_config(&crate::config::RuntimeConfig::from_lookup(|_| None));
        let mut state = ConnectionState {
            legacy_initialized: true,
            legacy_pinned: true,
            ..ConnectionState::default()
        };
        let malformed = json!({"jsonrpc":"2.0","method":"initialize","params":[]});
        let dispatched =
            handle_http_legacy(&mut state, &malformed, OutputChannel::Content, &app, &[]).await;
        assert_eq!(dispatched.status_hint, StatusHint::BadRequest);
        let WireOutcome::Response(err) = dispatched.outcome else {
            panic!("malformed legacy notification must not return Accepted");
        };
        assert_eq!(err["error"]["code"], -32600);

        let valid = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
        let accepted =
            handle_http_legacy(&mut state, &valid, OutputChannel::Content, &app, &[]).await;
        assert!(matches!(accepted.outcome, WireOutcome::Accepted));

        // SDK 2.0.0 `JSONRPCErrorResponseSchema` permits omitted `id` and
        // extension properties inside `error`.
        let idless_error = json!({
            "jsonrpc": "2.0",
            "error": {"code": -32700, "message": "Parse error", "reason": "extra"}
        });
        let accepted =
            handle_http_legacy(&mut state, &idless_error, OutputChannel::Content, &app, &[]).await;
        assert!(matches!(accepted.outcome, WireOutcome::Accepted));

        // SDK 2.0.0 `ResultSchema` requires optional `result._meta` to be an object.
        let bad_result = json!({"jsonrpc":"2.0","id":1,"result":{"_meta":3}});
        let rejected =
            handle_http_legacy(&mut state, &bad_result, OutputChannel::Content, &app, &[]).await;
        assert_eq!(rejected.status_hint, StatusHint::BadRequest);
        let WireOutcome::Response(err) = rejected.outcome else {
            panic!("malformed result._meta must return BadRequest");
        };
        assert_eq!(err["error"]["code"], -32600);
    }

    #[tokio::test]
    async fn legacy_initialize_after_modern_stdio_returns_32022_even_with_non_modern_meta() {
        let app = AppHandle::from_config(&crate::config::RuntimeConfig::from_lookup(|_| None));
        let mut state = ConnectionState::default();
        let modern_list = request(json!({
            ENVELOPE_PROTOCOL_VERSION: MODERN_PROTOCOL_VERSION,
            ENVELOPE_CLIENT_CAPABILITIES: {}
        }));
        let listed =
            handle_stdio_message(&mut state, &modern_list, OutputChannel::Content, &app, &[])
                .await
                .unwrap();
        assert!(listed.get("result").is_some());
        assert!(state.modern_established);

        // Legacy initialize with non-modern `_meta` and `clientCapabilities: null`
        // must still be classified as a legacy handshake attempt (-32022), not -32602.
        let legacy_init = json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "test-client", "version": "1.0.0" },
                "_meta": {
                    ENVELOPE_PROTOCOL_VERSION: "2025-03-26",
                    ENVELOPE_CLIENT_CAPABILITIES: null
                }
            }
        });
        let reply =
            handle_stdio_message(&mut state, &legacy_init, OutputChannel::Content, &app, &[])
                .await
                .unwrap();
        assert_eq!(reply["error"]["code"], -32022);
        assert_eq!(
            reply["error"]["data"],
            json!({ "supported": [MODERN_PROTOCOL_VERSION], "requested": "2025-03-26" })
        );

        // On a pinned modern stdio connection, unsupported methods (`ping`)
        // resolve to `-32601` before optional `_meta` field validation (`logLevel`).
        let mut ping = request(json!({
            ENVELOPE_PROTOCOL_VERSION: MODERN_PROTOCOL_VERSION,
            ENVELOPE_CLIENT_CAPABILITIES: {},
            "io.modelcontextprotocol/logLevel": "warn"
        }));
        ping["method"] = json!("ping");
        let reply = handle_stdio_message(&mut state, &ping, OutputChannel::Content, &app, &[])
            .await
            .unwrap();
        assert_eq!(reply["error"]["code"], -32601);

        // `subscriptions/listen` is entry-handled on pinned modern stdio and
        // retains `-32602` / `-32022` envelope errors instead of `-32601`.
        let mut listen_missing_caps = request(json!({
            ENVELOPE_PROTOCOL_VERSION: MODERN_PROTOCOL_VERSION
        }));
        listen_missing_caps["method"] = json!("subscriptions/listen");
        let reply = handle_stdio_message(
            &mut state,
            &listen_missing_caps,
            OutputChannel::Content,
            &app,
            &[],
        )
        .await
        .unwrap();
        assert_eq!(reply["error"]["code"], -32602);
        let mut listen_bad_rev = request(json!({
            ENVELOPE_PROTOCOL_VERSION: "1999-01-01",
            ENVELOPE_CLIENT_CAPABILITIES: {}
        }));
        listen_bad_rev["method"] = json!("subscriptions/listen");
        let reply = handle_stdio_message(
            &mut state,
            &listen_bad_rev,
            OutputChannel::Content,
            &app,
            &[],
        )
        .await
        .unwrap();
        assert_eq!(reply["error"]["code"], -32022);

        // Discovery alone keeps stdio in the probe phase (even after a modern
        // notification): invalid/unsupported envelopes return `-32602`/`-32022`
        // and legacy `initialize` can still fall back cleanly.
        let mut probe_state = ConnectionState::default();
        let mut discover = request(json!({
            ENVELOPE_PROTOCOL_VERSION: MODERN_PROTOCOL_VERSION,
            ENVELOPE_CLIENT_CAPABILITIES: {}
        }));
        discover["method"] = json!("server/discover");
        let discovered = handle_stdio_message(
            &mut probe_state,
            &discover,
            OutputChannel::Content,
            &app,
            &[],
        )
        .await
        .unwrap();
        assert!(discovered.get("result").is_some());
        assert!(probe_state.modern_established);
        assert!(!probe_state.modern_pinned);

        let modern_notif = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
            "params": {
                "_meta": {
                    ENVELOPE_PROTOCOL_VERSION: MODERN_PROTOCOL_VERSION,
                    ENVELOPE_CLIENT_CAPABILITIES: {}
                }
            }
        });
        assert!(handle_stdio_message(
            &mut probe_state,
            &modern_notif,
            OutputChannel::Content,
            &app,
            &[]
        )
        .await
        .is_none());
        assert!(!probe_state.modern_pinned);

        let mut missing_caps_ping = request(json!({
            ENVELOPE_PROTOCOL_VERSION: MODERN_PROTOCOL_VERSION
        }));
        missing_caps_ping["method"] = json!("ping");
        let reply = handle_stdio_message(
            &mut probe_state,
            &missing_caps_ping,
            OutputChannel::Content,
            &app,
            &[],
        )
        .await
        .unwrap();
        assert_eq!(reply["error"]["code"], -32602);

        let mut bad_rev_ping = request(json!({
            ENVELOPE_PROTOCOL_VERSION: "1999-01-01",
            ENVELOPE_CLIENT_CAPABILITIES: {}
        }));
        bad_rev_ping["method"] = json!("ping");
        let reply = handle_stdio_message(
            &mut probe_state,
            &bad_rev_ping,
            OutputChannel::Content,
            &app,
            &[],
        )
        .await
        .unwrap();
        assert_eq!(reply["error"]["code"], -32022);

        // Legacy initialize during the discovery probe falls back to legacy.
        let legacy_fallback = json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "test-client", "version": "1.0.0" }
            }
        });
        let reply = handle_stdio_message(
            &mut probe_state,
            &legacy_fallback,
            OutputChannel::Content,
            &app,
            &[],
        )
        .await
        .unwrap();
        assert_eq!(reply["result"]["protocolVersion"], "2025-03-26");
        assert!(probe_state.legacy_initialized);
        assert!(probe_state.legacy_pinned);
        assert!(!probe_state.modern_established);

        // Pinned modern stdio requires an envelope on `tools/call` even when `_meta` is absent.
        let tools = vec![ToolEntry {
            name: "test",
            declaration: json!({}),
            dispatch: |_, _| panic!("bare tools/call on pinned modern stdio must not execute"),
        }];
        let bare_call = json!({
            "jsonrpc": "2.0",
            "id": 21,
            "method": "tools/call",
            "params": { "name": "test", "arguments": {} }
        });
        let reply =
            handle_stdio_message(&mut state, &bare_call, OutputChannel::Content, &app, &tools)
                .await
                .unwrap();
        assert_eq!(reply["error"]["code"], -32602);
        assert!(reply["error"].get("data").is_none());
        assert!(reply["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Request is missing the required _meta envelope"));

        // Pinned modern codec `checkInboundEnvelope` validates structure
        // without re-running opening revision negotiation: a structurally
        // valid envelope naming `2099-01-01` still executes `server/discover`.
        let future_discover = json!({
            "jsonrpc": "2.0",
            "id": 22,
            "method": "server/discover",
            "params": {
                "_meta": {
                    ENVELOPE_PROTOCOL_VERSION: "2099-01-01",
                    ENVELOPE_CLIENT_CAPABILITIES: {}
                }
            }
        });
        let future_reply = handle_stdio_message(
            &mut state,
            &future_discover,
            OutputChannel::Content,
            &app,
            &[],
        )
        .await
        .unwrap();
        assert!(future_reply.get("result").is_some());

        // `subscriptions/listen` keeps entry-level envelope + revision checks.
        let bare_listen = json!({
            "jsonrpc": "2.0",
            "id": 23,
            "method": "subscriptions/listen"
        });
        let listen_missing =
            handle_stdio_message(&mut state, &bare_listen, OutputChannel::Content, &app, &[])
                .await
                .unwrap();
        assert_eq!(listen_missing["error"]["code"], -32602);
        assert!(listen_missing["error"].get("data").is_none());

        let future_listen = json!({
            "jsonrpc": "2.0",
            "id": 24,
            "method": "subscriptions/listen",
            "params": {
                "_meta": {
                    ENVELOPE_PROTOCOL_VERSION: "2099-01-01",
                    ENVELOPE_CLIENT_CAPABILITIES: {}
                }
            }
        });
        let listen_unsupported = handle_stdio_message(
            &mut state,
            &future_listen,
            OutputChannel::Content,
            &app,
            &[],
        )
        .await
        .unwrap();
        assert_eq!(listen_unsupported["error"]["code"], -32022);

        // Validated `subscriptions/listen` checks `params.notifications` and
        // acknowledges honored capabilities (both pinned and on opening).
        let listen_missing_filter = json!({
            "jsonrpc": "2.0",
            "id": 25,
            "method": "subscriptions/listen",
            "params": {
                "_meta": {
                    ENVELOPE_PROTOCOL_VERSION: MODERN_PROTOCOL_VERSION,
                    ENVELOPE_CLIENT_CAPABILITIES: {}
                }
            }
        });
        let err = handle_stdio_message(
            &mut state,
            &listen_missing_filter,
            OutputChannel::Content,
            &app,
            &[],
        )
        .await
        .unwrap();
        assert_eq!(err["error"]["code"], -32602);

        let listen_ok = json!({
            "jsonrpc": "2.0",
            "id": "sub-1",
            "method": "subscriptions/listen",
            "params": {
                "_meta": {
                    ENVELOPE_PROTOCOL_VERSION: MODERN_PROTOCOL_VERSION,
                    ENVELOPE_CLIENT_CAPABILITIES: {}
                },
                "notifications": {
                    "toolsListChanged": true,
                    "promptsListChanged": true
                }
            }
        });
        let mut opening_listen_state = ConnectionState::default();
        let ack = handle_stdio_message(
            &mut opening_listen_state,
            &listen_ok,
            OutputChannel::Content,
            &app,
            &[],
        )
        .await
        .unwrap();
        assert!(opening_listen_state.modern_pinned);
        assert_eq!(ack["method"], "notifications/subscriptions/acknowledged");
        assert_eq!(
            ack["params"]["notifications"],
            json!({"toolsListChanged": true})
        );
        assert_eq!(
            ack["params"]["_meta"]["io.modelcontextprotocol/subscriptionId"],
            json!("sub-1")
        );
        let cancel = json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": "sub-1" }
        });
        assert!(handle_stdio_message(
            &mut opening_listen_state,
            &cancel,
            OutputChannel::Content,
            &app,
            &[],
        )
        .await
        .is_none());
        assert!(opening_listen_state.stdio_subscriptions.is_empty());

        // Numeric subscription IDs normalize across float/int (`1.0` == `1`)
        // while staying distinct from string `"1"`, and capacity rejects even
        // reused IDs at 1,024 active subscriptions.
        let listen_float = json!({
            "jsonrpc": "2.0",
            "id": 1.0,
            "method": "subscriptions/listen",
            "params": {
                "_meta": {
                    ENVELOPE_PROTOCOL_VERSION: MODERN_PROTOCOL_VERSION,
                    ENVELOPE_CLIENT_CAPABILITIES: {}
                },
                "notifications": { "toolsListChanged": true }
            }
        });
        let listen_str_one = json!({
            "jsonrpc": "2.0",
            "id": "1",
            "method": "subscriptions/listen",
            "params": {
                "_meta": {
                    ENVELOPE_PROTOCOL_VERSION: MODERN_PROTOCOL_VERSION,
                    ENVELOPE_CLIENT_CAPABILITIES: {}
                },
                "notifications": { "toolsListChanged": true }
            }
        });
        assert!(handle_stdio_message(
            &mut opening_listen_state,
            &listen_float,
            OutputChannel::Content,
            &app,
            &[],
        )
        .await
        .is_some());
        assert!(handle_stdio_message(
            &mut opening_listen_state,
            &listen_str_one,
            OutputChannel::Content,
            &app,
            &[],
        )
        .await
        .is_some());
        assert_eq!(opening_listen_state.stdio_subscriptions.len(), 2);
        let cancel_int = json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": 1 }
        });
        assert!(handle_stdio_message(
            &mut opening_listen_state,
            &cancel_int,
            OutputChannel::Content,
            &app,
            &[],
        )
        .await
        .is_none());
        assert_eq!(opening_listen_state.stdio_subscriptions.len(), 1);
        assert!(opening_listen_state
            .stdio_subscriptions
            .iter()
            .any(|id| subscription_key(id) == Some(SubscriptionKey::Str("1"))));

        // Graceful shutdown drains remaining uncancelled subscriptions with
        // `resultType: "complete"`, subscriptionId, and serverInfo.
        let mut teardown_state = opening_listen_state.clone();
        let drained: Vec<Value> = teardown_state
            .drain_stdio_subscription_teardowns()
            .collect();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0]["id"], json!("1"));
        assert_eq!(drained[0]["result"]["resultType"], "complete");
        assert_eq!(
            drained[0]["result"]["_meta"]["io.modelcontextprotocol/subscriptionId"],
            json!("1")
        );
        assert_eq!(
            drained[0]["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
            crate::SERVER_NAME
        );
        assert!(teardown_state.stdio_subscriptions.is_empty());
        assert_eq!(teardown_state.stdio_subscription_id_bytes, 0);

        // Oversized string subscription IDs are bounded by aggregate ID bytes
        // even well below the 1,024-entry count limit.
        let mut byte_budget_state = opening_listen_state.clone();
        let oversized_id = "s".repeat(MAX_SUBSCRIPTION_ID_BYTES + 1);
        let oversized_listen = json!({
            "jsonrpc": "2.0",
            "id": oversized_id,
            "method": "subscriptions/listen",
            "params": {
                "_meta": {
                    ENVELOPE_PROTOCOL_VERSION: "2026-07-28",
                    ENVELOPE_CLIENT_CAPABILITIES: {}
                },
                "notifications": { "toolsListChanged": true }
            }
        });
        let byte_cap_err = handle_stdio_message(
            &mut byte_budget_state,
            &oversized_listen,
            OutputChannel::Content,
            &app,
            &[],
        )
        .await
        .unwrap();
        assert_eq!(byte_cap_err["error"]["code"], -32603);
        assert_eq!(
            byte_cap_err["error"]["message"],
            "Subscription limit reached"
        );
        assert_eq!(byte_budget_state.stdio_subscriptions.len(), 1);

        for idx in 0..(DEFAULT_MAX_SUBSCRIPTIONS as i64) {
            opening_listen_state.stdio_subscriptions.push(json!(idx));
        }
        let at_cap = handle_stdio_message(
            &mut opening_listen_state,
            &listen_str_one,
            OutputChannel::Content,
            &app,
            &[],
        )
        .await
        .unwrap();
        assert_eq!(at_cap["error"]["code"], -32603);
        assert_eq!(at_cap["error"]["message"], "Subscription limit reached");

        // Pinned modern stdio `initialize` without string `protocolVersion`
        // omits `requested` and uses SDK 2.0.0's no-version message.
        let nameless_init = json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "initialize",
            "params": {
                "_meta": { ENVELOPE_PROTOCOL_VERSION: "2025-03-26" }
            }
        });
        let rejected = handle_stdio_message(
            &mut opening_listen_state,
            &nameless_init,
            OutputChannel::Content,
            &app,
            &[],
        )
        .await
        .unwrap();
        assert_eq!(rejected["error"]["code"], -32022);
        assert_eq!(
            rejected["error"]["message"],
            "Unsupported protocol version: the request did not name a protocol version"
        );
        assert_eq!(
            rejected["error"]["data"],
            json!({ "supported": [MODERN_PROTOCOL_VERSION] })
        );

        // Modern `tools/call` with non-string `requestState` is rejected with
        // `-32602` (`data.reason: "invalid_request_state"`) without executing
        // the tool, and modern `tools/list` with non-string `cursor` returns `-32603`.
        let bad_state_call = json!({
            "jsonrpc": "2.0",
            "id": 100,
            "method": "tools/call",
            "params": {
                "_meta": {
                    ENVELOPE_PROTOCOL_VERSION: MODERN_PROTOCOL_VERSION,
                    ENVELOPE_CLIENT_CAPABILITIES: {}
                },
                "name": "test",
                "arguments": {},
                "requestState": 65
            }
        });
        let err = handle_stdio_message(
            &mut opening_listen_state,
            &bad_state_call,
            OutputChannel::Content,
            &app,
            &tools,
        )
        .await
        .unwrap();
        assert_eq!(err["error"]["code"], -32602);
        assert_eq!(err["error"]["data"]["reason"], "invalid_request_state");

        let bad_cursor_list = json!({
            "jsonrpc": "2.0",
            "id": 101,
            "method": "tools/list",
            "params": {
                "_meta": {
                    ENVELOPE_PROTOCOL_VERSION: MODERN_PROTOCOL_VERSION,
                    ENVELOPE_CLIENT_CAPABILITIES: {}
                },
                "cursor": 2
            }
        });
        let err = handle_stdio_message(
            &mut opening_listen_state,
            &bad_cursor_list,
            OutputChannel::Content,
            &app,
            &tools,
        )
        .await
        .unwrap();
        assert_eq!(err["error"]["code"], -32603);

        // Legacy-pinned stdio also enforces `requestState` (-32602), legacy
        // `params.task` (-32602), and `tools/list` `cursor` (-32603) even when
        // messages carry modern `_meta` without `clientInfo`.
        let mut legacy_state = ConnectionState {
            legacy_initialized: true,
            legacy_pinned: true,
            ..ConnectionState::default()
        };
        let err = handle_stdio_message(
            &mut legacy_state,
            &bad_state_call,
            OutputChannel::Content,
            &app,
            &tools,
        )
        .await
        .unwrap();
        assert_eq!(err["error"]["code"], -32602);
        assert_eq!(err["error"]["data"]["reason"], "invalid_request_state");

        let bad_task_call = json!({
            "jsonrpc": "2.0",
            "id": 102,
            "method": "tools/call",
            "params": {
                "_meta": {
                    ENVELOPE_PROTOCOL_VERSION: MODERN_PROTOCOL_VERSION,
                    ENVELOPE_CLIENT_CAPABILITIES: {}
                },
                "name": "test",
                "arguments": {},
                "task": { "ttl": "5" }
            }
        });
        let err = handle_stdio_message(
            &mut legacy_state,
            &bad_task_call,
            OutputChannel::Content,
            &app,
            &tools,
        )
        .await
        .unwrap();
        assert_eq!(err["error"]["code"], -32602);

        let err = handle_stdio_message(
            &mut legacy_state,
            &bad_cursor_list,
            OutputChannel::Content,
            &app,
            &tools,
        )
        .await
        .unwrap();
        assert_eq!(err["error"]["code"], -32603);
        let msg = err["error"]["message"].as_str().unwrap();
        let issues: Value = serde_json::from_str(msg)
            .expect("tools/list cursor error must be a JSON-parseable Zod issue array");
        assert_eq!(issues[0]["path"], json!(["params", "cursor"]));
        assert_eq!(issues[0]["expected"], "string");
        assert!(issues[0]["message"].as_str().unwrap().contains("number"));

        // Partial envelope on pinned modern stdio (only `clientCapabilities`
        // without `protocolVersion`) reports an invalid incomplete envelope
        // rather than claiming the entire envelope is missing.
        let partial_env_list = json!({
            "jsonrpc": "2.0",
            "id": 103,
            "method": "tools/list",
            "params": {
                "_meta": {
                    ENVELOPE_CLIENT_CAPABILITIES: {}
                }
            }
        });
        let err = handle_stdio_message(
            &mut opening_listen_state,
            &partial_env_list,
            OutputChannel::Content,
            &app,
            &tools,
        )
        .await
        .unwrap();
        assert_eq!(err["error"]["code"], -32602);
        let msg = err["error"]["message"].as_str().unwrap();
        assert_eq!(
            msg,
            "Invalid _meta envelope for protocol revision 2026-07-28: Invalid input: expected string, received undefined",
            "partial envelope must report missing protocolVersion issue without field prefix"
        );

        // SDK 2.0.0 pinned-modern `checkInboundEnvelope` collects ALL nested
        // clientInfo / clientCapabilities issues and joins issue messages
        // without field-name prefixes.
        let empty_client_info_list = json!({
            "jsonrpc": "2.0",
            "id": 104,
            "method": "tools/list",
            "params": {
                "_meta": {
                    ENVELOPE_PROTOCOL_VERSION: "2026-07-28",
                    ENVELOPE_CLIENT_CAPABILITIES: {},
                    "io.modelcontextprotocol/clientInfo": {}
                }
            }
        });
        let err = handle_stdio_message(
            &mut opening_listen_state,
            &empty_client_info_list,
            OutputChannel::Content,
            &app,
            &tools,
        )
        .await
        .unwrap();
        assert_eq!(err["error"]["code"], -32602);
        assert!(err["error"].get("data").is_none());
        assert_eq!(
            err["error"]["message"],
            "Invalid _meta envelope for protocol revision 2026-07-28: Invalid input: expected string, received undefined; Invalid input: expected string, received undefined"
        );

        // After `server/discover` -> bare `ping`, stdio pins legacy so a
        // subsequent modern `tools/list` returns legacy shape and a later
        // legacy `initialize` succeeds (after rejecting an incomplete one).
        let mut fallback_state = ConnectionState::default();
        let _ = handle_stdio_message(
            &mut fallback_state,
            &discover,
            OutputChannel::Content,
            &app,
            &[],
        )
        .await
        .unwrap();
        let bare_ping = json!({"jsonrpc": "2.0", "id": 30, "method": "ping"});
        let pong = handle_stdio_message(
            &mut fallback_state,
            &bare_ping,
            OutputChannel::Content,
            &app,
            &[],
        )
        .await
        .unwrap();
        assert_eq!(pong["result"], json!({}));
        assert!(fallback_state.legacy_pinned);
        let listed = handle_stdio_message(
            &mut fallback_state,
            &modern_list,
            OutputChannel::Content,
            &app,
            &[],
        )
        .await
        .unwrap();
        assert!(listed["result"].get("_meta").is_none());
        let bad_init = json!({
            "jsonrpc": "2.0",
            "id": 31,
            "method": "initialize",
            "params": { "_meta": { ENVELOPE_PROTOCOL_VERSION: MODERN_PROTOCOL_VERSION } }
        });
        let err = handle_stdio_message(
            &mut fallback_state,
            &bad_init,
            OutputChannel::Content,
            &app,
            &[],
        )
        .await
        .unwrap();
        assert_eq!(err["error"]["code"], -32603);
        assert!(!fallback_state.legacy_initialized);
        let ok_init = handle_stdio_message(
            &mut fallback_state,
            &legacy_fallback,
            OutputChannel::Content,
            &app,
            &[],
        )
        .await
        .unwrap();
        assert_eq!(ok_init["result"]["protocolVersion"], "2025-03-26");
        assert!(fallback_state.legacy_initialized);

        // SDK 2.0.0 `classifyOpeningMessage`: an ID-less `initialize` carrying
        // a pre-modern or incomplete envelope during opening/probe pins legacy
        // (and stays silent as a notification) so a subsequent modern
        // `tools/list` returns legacy output without `_meta`.
        for init_notif in [
            json!({
                "jsonrpc": "2.0",
                "method": "initialize",
                "params": {
                    "_meta": { ENVELOPE_PROTOCOL_VERSION: "2025-03-26" }
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "initialize",
                "params": {
                    "_meta": { ENVELOPE_PROTOCOL_VERSION: MODERN_PROTOCOL_VERSION }
                }
            }),
        ] {
            let mut notif_state = ConnectionState::default();
            assert!(handle_stdio_message(
                &mut notif_state,
                &init_notif,
                OutputChannel::Content,
                &app,
                &[],
            )
            .await
            .is_none());
            assert!(notif_state.legacy_pinned);
            assert!(!notif_state.modern_pinned);
            let listed = handle_stdio_message(
                &mut notif_state,
                &modern_list,
                OutputChannel::Content,
                &app,
                &[],
            )
            .await
            .unwrap();
            assert!(listed["result"].get("_meta").is_none());
        }
    }
}
