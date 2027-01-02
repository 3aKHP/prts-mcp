//! Shared message router: one code path serves HTTP (both eras) and stdio,
//! parameterized by per-connection/session state and the resolved channel.

use serde_json::{json, Value};

use super::jsonrpc;
use super::{
    ENVELOPE_CLIENT_CAPABILITIES, ENVELOPE_CLIENT_INFO, ENVELOPE_PROTOCOL_VERSION,
    LEGACY_FALLBACK_VERSION, LEGACY_PROTOCOL_VERSIONS, MODERN_PROTOCOL_VERSION,
};
use crate::tools::output::OutputChannel;
use crate::tools::{AppHandle, DispatchResult, ToolEntry};

/// Per-connection (stdio) / per-session (HTTP legacy) protocol state.
#[derive(Default, Clone)]
pub struct ConnectionState {
    pub legacy_initialized: bool,
    pub modern_established: bool,
}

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

/// The SDK-level `Invalid tools/call request: [...]` pretty-printed zod issue.
fn invalid_tools_call_issue(expected: &str, path: &[&str], received: &str) -> String {
    let mut path_arr = Vec::new();
    for p in path {
        path_arr.push(json!(p));
    }
    let issue = json!({
        "expected": expected,
        "code": "invalid_type",
        "path": path_arr,
        "message": format!("Invalid input: expected {expected}, received {received}"),
    });
    format!(
        "Invalid tools/call request: {}",
        serde_json::to_string_pretty(&json!([issue])).unwrap_or_default()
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
    let id = jsonrpc::request_id(message);
    let method = jsonrpc::method_of(message).unwrap_or("");
    let params = jsonrpc::params_of(message);

    match method {
        // A bare ping must not re-enable legacy methods on modern-only stdio.
        "ping"
            if !jsonrpc::is_notification(message)
                && (state.legacy_initialized || !state.modern_established) =>
        {
            Dispatched {
                outcome: WireOutcome::Response(jsonrpc::response(id, json!({}))),
                status_hint: StatusHint::Ok,
            }
        }
        "initialize" => {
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
            let requested = params
                .and_then(|p| p.get("protocolVersion"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            Dispatched {
                outcome: WireOutcome::Response(jsonrpc::response(id, initialize_result(requested))),
                status_hint: StatusHint::Ok,
            }
        }
        "notifications/initialized" => Dispatched {
            outcome: WireOutcome::Accepted,
            status_hint: StatusHint::Ok,
        },
        "tools/list" => Dispatched {
            outcome: WireOutcome::Response(jsonrpc::response(id, tools_list_result(tools))),
            status_hint: StatusHint::Ok,
        },
        "tools/call" => handle_tools_call(id, params, channel, app, tools, false).await,
        _ if jsonrpc::is_notification(message) => {
            // Unknown notifications on an established session: 202, no body.
            Dispatched {
                outcome: WireOutcome::Accepted,
                status_hint: StatusHint::Ok,
            }
        }
        _ => Dispatched {
            outcome: WireOutcome::Response(jsonrpc::error(id, -32601, "Method not found", None)),
            status_hint: StatusHint::NotFound,
        },
    }
}

pub(super) const REQUIRED_META: [&str; 2] =
    [ENVELOPE_PROTOCOL_VERSION, ENVELOPE_CLIENT_CAPABILITIES];

/// Missing keys take precedence over type errors, regardless of insertion
/// order. clientInfo is optional in the frozen 2026 request schema.
fn validate_modern_envelope(message: &Value) -> Result<&str, Value> {
    let invalid = |key: &str, problem: &str| {
        jsonrpc::error(
            jsonrpc::request_id(message),
            -32602,
            &format!("Invalid _meta envelope for protocol revision {MODERN_PROTOCOL_VERSION}: {key}: {problem}"),
            Some(json!({ "envelope": { "key": key, "problem": problem } })),
        )
    };
    let wrong_type = |key: &str, expected: &str, value: Option<&Value>| {
        invalid(
            key,
            &format!(
                "Invalid input: expected {expected}, received {}",
                js_received(value)
            ),
        )
    };
    let meta = message.pointer("/params/_meta");
    let Some(meta) = meta.and_then(Value::as_object) else {
        return Err(wrong_type("_meta", "object", meta));
    };
    for key in REQUIRED_META {
        if !meta.contains_key(key) {
            return Err(invalid(key, "missing"));
        }
    }
    let version = meta.get(ENVELOPE_PROTOCOL_VERSION);
    let Some(version) = version.and_then(Value::as_str) else {
        return Err(wrong_type(ENVELOPE_PROTOCOL_VERSION, "string", version));
    };
    if let Some(info) = meta.get(ENVELOPE_CLIENT_INFO) {
        if !info.is_object() {
            return Err(wrong_type(ENVELOPE_CLIENT_INFO, "object", Some(info)));
        }
        for key in ["name", "version"] {
            if !info.get(key).is_some_and(Value::is_string) {
                return Err(wrong_type(
                    &format!("{ENVELOPE_CLIENT_INFO}.{key}"),
                    "string",
                    info.get(key),
                ));
            }
        }
    }
    let capabilities = &meta[ENVELOPE_CLIENT_CAPABILITIES];
    if !capabilities.is_object() {
        return Err(wrong_type(
            ENVELOPE_CLIENT_CAPABILITIES,
            "object",
            Some(capabilities),
        ));
    }
    Ok(version)
}

fn unsupported_version(message: &Value, version: &str) -> Value {
    jsonrpc::error(
        jsonrpc::request_id(message),
        -32022,
        &format!("Unsupported protocol version: {version}"),
        Some(json!({ "supported": [MODERN_PROTOCOL_VERSION], "requested": version })),
    )
}

/// HTTP routing headers apply to every message in the request body.
pub(super) struct ModernHeaders<'a> {
    pub version: Option<&'a str>,
    pub method: Option<&'a str>,
    pub name: Option<&'a str>,
}

fn validate_modern_request(
    message: &Value,
    headers: Option<&ModernHeaders<'_>>,
) -> Result<(), Value> {
    let version = validate_modern_envelope(message)?;
    let method = jsonrpc::method_of(message).unwrap_or("");
    let mismatch = |header: &str, body: String| {
        jsonrpc::error(
            jsonrpc::request_id(message),
            -32020,
            &format!("Bad Request: the request headers and body disagree: {body}"),
            Some(json!({"mismatch": {"header":header,"body":body}})),
        )
    };
    if let Some(header) = headers.and_then(|h| h.version).filter(|&v| v != version) {
        return Err(mismatch(header, format!("the body envelope names protocol version {version} but the MCP-Protocol-Version header names {header}")));
    }
    if let Some(header) = headers.and_then(|h| h.method).filter(|&v| v != method) {
        return Err(mismatch(
            header,
            format!("the body names method {method} but the Mcp-Method header names {header}"),
        ));
    }
    if version != MODERN_PROTOCOL_VERSION {
        return Err(unsupported_version(message, version));
    }
    let Some(headers) = headers.filter(|_| !jsonrpc::is_notification(message)) else {
        return Ok(());
    };
    if headers.method.is_none() {
        return Err(mismatch(
            "(missing)",
            format!("the body names method {method} but the required Mcp-Method header is absent"),
        ));
    }
    let field = match method {
        "tools/call" | "prompts/get" => "name",
        "resources/read" => "uri",
        _ => return Ok(()),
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
    Ok(())
}

fn decode_mcp_name(header: &str) -> Option<String> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    match header
        .strip_prefix("=?base64?")
        .and_then(|v| v.strip_suffix("?="))
    {
        Some(encoded) => String::from_utf8(STANDARD.decode(encoded).ok()?).ok(),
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
        "tools/list" => Dispatched {
            outcome: WireOutcome::Response(jsonrpc::response(
                id,
                modernize_result(tools_list_result(tools), true),
            )),
            status_hint: StatusHint::Ok,
        },
        "tools/call" => handle_tools_call(id, params, channel, app, tools, true).await,
        _ => Dispatched {
            outcome: WireOutcome::Response(jsonrpc::error(id, -32601, "Method not found", None)),
            status_hint: StatusHint::NotFound,
        },
    }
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
    if jsonrpc::has_modern_envelope(message)
        || message
            .pointer("/params/_meta")
            .is_some_and(|meta| !meta.is_object())
    {
        if let Err(error) = validate_modern_request(message, None) {
            return (!jsonrpc::is_notification(message)).then_some(error);
        }
        state.modern_established = true;
        let dispatched = handle_modern_message(message, channel, app, tools).await;
        return match dispatched.outcome {
            WireOutcome::Response(v) => Some(v),
            WireOutcome::Accepted => None,
        };
    }
    if jsonrpc::method_of(message) == Some("initialize") && state.modern_established {
        let requested = message
            .get("params")
            .and_then(|p| p.get("protocolVersion"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        return Some(unsupported_version(message, requested));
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
    if let Err(error) = validate_modern_request(message, headers) {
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

    #[tokio::test]
    async fn malformed_opening_requests_do_not_establish_modern_stdio() {
        let app = AppHandle::from_config(&crate::config::RuntimeConfig::from_lookup(|_| None));
        let mut state = ConnectionState::default();
        for value in [
            json!(null),
            json!([]),
            json!(false),
            json!(42),
            json!("bad"),
        ] {
            let error = handle_stdio_message(
                &mut state,
                &request(value),
                OutputChannel::Content,
                &app,
                &[],
            )
            .await
            .unwrap();
            assert_eq!(error["error"]["code"], -32602);
            assert_eq!(error["error"]["data"]["envelope"]["key"], "_meta");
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
        let init = json!({"id":8,"method":"initialize","params":{"protocolVersion":"2025-03-26"}});
        let reply = handle_stdio_message(&mut state, &init, OutputChannel::Content, &app, &[])
            .await
            .unwrap();
        assert_eq!(reply["result"]["protocolVersion"], "2025-03-26");
    }
}
