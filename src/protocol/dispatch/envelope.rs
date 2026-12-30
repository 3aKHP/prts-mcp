//! Reserved request metadata in the frozen 2026-07-28 SDK. Unknown fields
//! are extensions. Missing required keys precede errors in present fields.

use super::{js_received, jsonrpc, REQUIRED_META};
use crate::protocol::{
    ENVELOPE_CLIENT_CAPABILITIES as CAPS, ENVELOPE_CLIENT_INFO as INFO,
    ENVELOPE_PROTOCOL_VERSION as VERSION, MODERN_PROTOCOL_VERSION,
};
use serde_json::{json, Value};

const LOG_LEVEL: &str = "io.modelcontextprotocol/logLevel";
const RELATED_TASK: &str = "io.modelcontextprotocol/related-task";
const RESERVED_ENVELOPE_KEYS: [&str; 4] = [VERSION, INFO, CAPS, LOG_LEVEL];

struct Issue {
    key: String,
    problem: String,
}

impl Issue {
    fn new(key: &str, problem: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            problem: problem.into(),
        }
    }

    fn wrong_type(key: &str, expected: &str, value: Option<&Value>) -> Self {
        Self::new(
            key,
            format!(
                "Invalid input: expected {expected}, received {}",
                js_received(value)
            ),
        )
    }

    fn response(self, message: &Value) -> Value {
        let Self { key, problem } = self;
        jsonrpc::error(
            jsonrpc::request_id(message),
            -32602,
            &format!("Invalid _meta envelope for protocol revision {MODERN_PROTOCOL_VERSION}: {key}: {problem}"),
            Some(json!({ "envelope": { "key": key, "problem": problem } })),
        )
    }
}

fn string_field(parent: &Value, path: &str, key: &str, required: bool) -> Result<(), Issue> {
    let value = parent.get(key);
    if (required || value.is_some()) && !value.is_some_and(Value::is_string) {
        return Err(Issue::wrong_type(&format!("{path}.{key}"), "string", value));
    }
    Ok(())
}

fn check_choice(value: &Value, path: &str, choices: &[&str]) -> Result<(), Issue> {
    if !value.as_str().is_some_and(|s| choices.contains(&s)) {
        return Err(Issue::new(
            path,
            format!(
                r#"Invalid option: expected one of "{}""#,
                choices.join(r#""|""#)
            ),
        ));
    }
    Ok(())
}

fn check_icon(icon: &Value, index: usize) -> Result<(), Issue> {
    let path = format!("{INFO}.icons.{index}");
    if !icon.is_object() {
        return Err(Issue::wrong_type(&path, "object", Some(icon)));
    }
    string_field(icon, &path, "src", true)?;
    string_field(icon, &path, "mimeType", false)?;
    if let Some(sizes) = icon.get("sizes") {
        let sizes = sizes
            .as_array()
            .ok_or_else(|| Issue::wrong_type(&format!("{path}.sizes"), "array", Some(sizes)))?;
        for (i, size) in sizes.iter().enumerate() {
            if !size.is_string() {
                return Err(Issue::wrong_type(
                    &format!("{path}.sizes.{i}"),
                    "string",
                    Some(size),
                ));
            }
        }
    }
    if let Some(theme) = icon.get("theme") {
        check_choice(theme, &format!("{path}.theme"), &["light", "dark"])?;
    }
    Ok(())
}

fn check_client_info(info: &Value) -> Result<(), Issue> {
    if !info.is_object() {
        return Err(Issue::wrong_type(INFO, "object", Some(info)));
    }
    string_field(info, INFO, "name", true)?;
    string_field(info, INFO, "title", false)?;
    if let Some(icons) = info.get("icons") {
        let icons = icons
            .as_array()
            .ok_or_else(|| Issue::wrong_type(&format!("{INFO}.icons"), "array", Some(icons)))?;
        for (i, icon) in icons.iter().enumerate() {
            check_icon(icon, i)?;
        }
    }
    string_field(info, INFO, "version", true)?;
    string_field(info, INFO, "websiteUrl", false)?;
    string_field(info, INFO, "description", false)
}

// The SDK distinguishes object schemas from string-keyed records in errors.
fn capability_object<'a>(
    value: Option<&'a Value>,
    path: &str,
    expected: &str,
) -> Result<Option<&'a Value>, Issue> {
    if value.is_some_and(|v| !v.is_object()) {
        return Err(Issue::wrong_type(
            &format!("{CAPS}.{path}"),
            expected,
            value,
        ));
    }
    Ok(value)
}

fn check_record_map(caps: &Value, key: &str) -> Result<(), Issue> {
    if let Some(value) = caps.get(key) {
        let entries = value
            .as_object()
            .ok_or_else(|| Issue::wrong_type(&format!("{CAPS}.{key}"), "record", Some(value)))?;
        for (name, entry) in entries {
            if !entry.is_object() {
                return Err(Issue::wrong_type(
                    &format!("{CAPS}.{key}.{name}"),
                    "record",
                    Some(entry),
                ));
            }
        }
    }
    Ok(())
}

fn check_capabilities(caps: &Value) -> Result<(), Issue> {
    if !caps.is_object() {
        return Err(Issue::wrong_type(CAPS, "object", Some(caps)));
    }
    check_record_map(caps, "experimental")?;
    if let Some(sampling) = capability_object(caps.get("sampling"), "sampling", "object")? {
        capability_object(sampling.get("context"), "sampling.context", "record")?;
        capability_object(sampling.get("tools"), "sampling.tools", "record")?;
    }
    if let Some(elicitation) = capability_object(caps.get("elicitation"), "elicitation", "object")?
    {
        if let Some(form) =
            capability_object(elicitation.get("form"), "elicitation.form", "object")?
        {
            check_bool(form, "applyDefaults", "elicitation.form")?;
        }
        capability_object(elicitation.get("url"), "elicitation.url", "record")?;
    }
    if let Some(roots) = capability_object(caps.get("roots"), "roots", "object")? {
        check_bool(roots, "listChanged", "roots")?;
    }
    check_record_map(caps, "extensions")
}

fn check_bool(parent: &Value, key: &str, path: &str) -> Result<(), Issue> {
    if let Some(value) = parent.get(key).filter(|v| !v.is_boolean()) {
        return Err(Issue::wrong_type(
            &format!("{CAPS}.{path}.{key}"),
            "boolean",
            Some(value),
        ));
    }
    Ok(())
}

/// The pinned SDK uses the same string-or-safe-integer union for request
/// IDs and progress tokens. JSON numbers such as 1.0 are integral in JS.
fn check_string_or_integer(value: &Value) -> Result<(), &'static str> {
    if value.is_string() {
        return Ok(());
    }
    let Some(n) = value.as_f64().filter(|n| n.fract() == 0.0) else {
        return Err("Invalid input");
    };
    if n > 9_007_199_254_740_991.0 {
        return Err("Too big: expected int to be <=9007199254740991");
    }
    if n < -9_007_199_254_740_991.0 {
        return Err("Too small: expected int to be >=-9007199254740991");
    }
    Ok(())
}

fn invalid_message_with_id(id: Value) -> Value {
    jsonrpc::error(
        id,
        -32600,
        "Bad Request: the request body is not a valid JSON-RPC message",
        None,
    )
}

// An invalid ID or a malformed notification has no usable response ID.
fn invalid_message() -> Value {
    invalid_message_with_id(Value::Null)
}

/// Match SDK `echoableRequestId`: for a JSON-RPC object with a string `method`,
/// preserve a string or numeric `id` on `-32600` rejections; otherwise `null`.
fn echoable_request_id(message: &Value) -> Value {
    let Some(obj) = message.as_object() else {
        return Value::Null;
    };
    if obj.get("method").and_then(Value::as_str).is_none() {
        return Value::Null;
    }
    match obj.get("id") {
        Some(id @ (Value::String(_) | Value::Number(_))) => id.clone(),
        _ => Value::Null,
    }
}

pub(crate) fn validate_request_id(message: &Value) -> Result<(), Value> {
    if let Some(id) = message.get("id") {
        check_string_or_integer(id)
            .map_err(|_| invalid_message_with_id(echoable_request_id(message)))?;
    }
    Ok(())
}

/// Structural predicate for client-sent JSON-RPC 2.0 response frames
/// (`JSONRPCResultResponseSchema` / `JSONRPCErrorResponseSchema` in SDK 2.0.0,
/// where `id` is optional on error responses).
pub(crate) fn is_valid_jsonrpc_response(message: &Value) -> bool {
    let Some(obj) = message.as_object() else {
        return false;
    };
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") || obj.contains_key("method") {
        return false;
    }
    if let Some(id) = obj.get("id") {
        if check_string_or_integer(id).is_err() {
            return false;
        }
    }
    match (obj.get("result"), obj.get("error")) {
        (Some(result), None) => {
            obj.contains_key("id")
                && result
                    .as_object()
                    .is_some_and(|r| r.get("_meta").is_none_or(Value::is_object))
                && obj
                    .keys()
                    .all(|k| matches!(k.as_str(), "jsonrpc" | "id" | "result"))
        }
        (None, Some(err)) => {
            let valid_err = err.as_object().is_some_and(|e| {
                e.get("code").is_some_and(|c| {
                    c.as_f64().is_some_and(|n| {
                        n.fract() == 0.0
                            && (-9_007_199_254_740_991.0..=9_007_199_254_740_991.0).contains(&n)
                    })
                }) && e.get("message").is_some_and(Value::is_string)
            });
            valid_err
                && obj
                    .keys()
                    .all(|k| matches!(k.as_str(), "jsonrpc" | "id" | "error"))
        }
        _ => false,
    }
}

/// Validate one message against the pinned SDK 2.0.0 `JSONRPCMessageSchema`
/// union (request, notification, result response, or error response).
pub(crate) fn validate_jsonrpc_message_union(message: &Value) -> Result<(), Value> {
    if is_valid_jsonrpc_response(message) {
        return Ok(());
    }
    validate_modern_jsonrpc_shape(message)
}

/// SDK 2.0.0 `ClientTasksCapabilitySchema` (legacy `initialize` only).
fn check_legacy_tasks_capability(tasks: &Value) -> Result<(), Issue> {
    let Some(obj) = tasks.as_object() else {
        return Err(Issue::wrong_type(
            &format!("{CAPS}.tasks"),
            "object",
            Some(tasks),
        ));
    };
    capability_object(obj.get("list"), "tasks.list", "record")?;
    capability_object(obj.get("cancel"), "tasks.cancel", "record")?;
    if let Some(requests) = capability_object(obj.get("requests"), "tasks.requests", "object")? {
        if let Some(sampling) = capability_object(
            requests.get("sampling"),
            "tasks.requests.sampling",
            "object",
        )? {
            capability_object(
                sampling.get("createMessage"),
                "tasks.requests.sampling.createMessage",
                "record",
            )?;
        }
        if let Some(elicitation) = capability_object(
            requests.get("elicitation"),
            "tasks.requests.elicitation",
            "object",
        )? {
            capability_object(
                elicitation.get("create"),
                "tasks.requests.elicitation.create",
                "record",
            )?;
        }
    }
    Ok(())
}

fn legacy_issue_path_segments(
    legacy_prefix: &[&str],
    modern_prefix: &str,
    key: &str,
) -> Vec<Value> {
    let mut path: Vec<Value> = legacy_prefix.iter().map(|s| json!(s)).collect();
    let rest = if key == modern_prefix {
        ""
    } else if let Some(stripped) = key
        .strip_prefix(modern_prefix)
        .and_then(|s| s.strip_prefix('.'))
    {
        stripped
    } else {
        key
    };
    if !rest.is_empty() {
        for segment in rest.split('.') {
            if let Ok(index) = segment.parse::<usize>() {
                path.push(json!(index));
            } else {
                path.push(json!(segment));
            }
        }
    }
    path
}

fn legacy_zod_issue(legacy_prefix: &[&str], modern_prefix: &str, issue: Issue) -> Value {
    json!({
        "code": "invalid_type",
        "path": legacy_issue_path_segments(legacy_prefix, modern_prefix, &issue.key),
        "message": issue.problem,
    })
}

/// SDK 2.0.0 `isInitializeRequest` (`InitializeRequestSchema`): validates
/// `method == "initialize"` and `params` containing string `protocolVersion`,
/// valid `capabilities` (including legacy `tasks`), and valid `clientInfo`.
/// Applies to both requests and ID-less frames (matching Zod's inner
/// `InitializeRequestSchema`, used for established-session duplicate-init
/// preflight), returning a JSON-parseable Zod issue array containing all
/// invalid fields on failure.
pub(crate) fn validate_legacy_initialize_payload(message: &Value) -> Result<(), String> {
    if jsonrpc::method_of(message) != Some("initialize") {
        return Err(super::format_zod_issues(&[json!({
            "code": "invalid_value",
            "path": ["method"],
            "message": "Invalid input: expected \"initialize\"",
        })]));
    }
    if validate_modern_jsonrpc_shape(message).is_err() {
        return Err(super::format_zod_issues(&[json!({
            "code": "custom",
            "path": [],
            "message": "Invalid JSON-RPC message",
        })]));
    }
    let Some(params) = message.get("params").and_then(Value::as_object) else {
        return Err(super::format_zod_issues(&[super::zod_type_issue(
            "object",
            &["params"],
            js_received(message.get("params")),
        )]));
    };
    let mut issues = Vec::new();
    if !params.get("protocolVersion").is_some_and(Value::is_string) {
        issues.push(super::zod_type_issue(
            "string",
            &["params", "protocolVersion"],
            js_received(params.get("protocolVersion")),
        ));
    }
    match params.get("capabilities") {
        None => issues.push(super::zod_type_issue(
            "object",
            &["params", "capabilities"],
            "undefined",
        )),
        Some(caps) if !caps.is_object() => issues.push(super::zod_type_issue(
            "object",
            &["params", "capabilities"],
            js_received(Some(caps)),
        )),
        Some(caps) => {
            if let Err(issue) = check_capabilities(caps) {
                issues.push(legacy_zod_issue(&["params", "capabilities"], CAPS, issue));
            }
            if let Some(tasks) = caps.get("tasks") {
                if let Err(issue) = check_legacy_tasks_capability(tasks) {
                    issues.push(legacy_zod_issue(&["params", "capabilities"], CAPS, issue));
                }
            }
        }
    }
    match params.get("clientInfo") {
        None => issues.push(super::zod_type_issue(
            "object",
            &["params", "clientInfo"],
            "undefined",
        )),
        Some(info) if !info.is_object() => issues.push(super::zod_type_issue(
            "object",
            &["params", "clientInfo"],
            js_received(Some(info)),
        )),
        Some(info) => {
            if let Err(issue) = check_client_info(info) {
                issues.push(legacy_zod_issue(&["params", "clientInfo"], INFO, issue));
            }
        }
    }
    if issues.is_empty() {
        Ok(())
    } else {
        Err(super::format_zod_issues(&issues))
    }
}

pub(crate) fn is_legacy_initialize_payload(message: &Value) -> bool {
    validate_legacy_initialize_payload(message).is_ok()
}

/// Stricter ID-bearing legacy `initialize` check used for session allocation.
pub(crate) fn is_valid_legacy_initialize(message: &Value) -> bool {
    !jsonrpc::is_notification(message) && is_legacy_initialize_payload(message)
}

/// Top-level JSON-RPC object keys allowed by the pinned SDK's strict
/// `JSONRPCRequestSchema` / `JSONRPCNotificationSchema` (extensions belong
/// inside `params._meta`, not at the top level).
fn has_only_jsonrpc_keys(obj: &serde_json::Map<String, Value>, allow_id: bool) -> bool {
    obj.keys()
        .all(|k| matches!(k.as_str(), "jsonrpc" | "method" | "params") || (allow_id && k == "id"))
}

/// Shared `RequestMetaSchema` field checks (`progressToken` and
/// `io.modelcontextprotocol/related-task`) enforced by the pinned SDK at the
/// JSON-RPC message boundary before per-request envelope checks.
fn check_meta_fields(id: Value, meta_obj: &serde_json::Map<String, Value>) -> Result<(), Value> {
    if let Some(token) = meta_obj.get("progressToken") {
        check_string_or_integer(token).map_err(|_| invalid_message_with_id(id.clone()))?;
    }
    if let Some(related) = meta_obj.get(RELATED_TASK) {
        let valid = related
            .as_object()
            .and_then(|obj| obj.get("taskId"))
            .is_some_and(Value::is_string);
        if !valid {
            return Err(invalid_message_with_id(id));
        }
    }
    Ok(())
}

fn check_notification_meta(message: &Value) -> Result<(), Value> {
    let Some(params) = message.get("params") else {
        return Ok(());
    };
    let Some(params_obj) = params.as_object() else {
        return Err(invalid_message());
    };
    let Some(meta) = params_obj.get("_meta") else {
        return Ok(());
    };
    let Some(meta_obj) = meta.as_object() else {
        return Err(invalid_message());
    };
    check_meta_fields(Value::Null, meta_obj)
}

/// Validate shared JSON-RPC 2.0 message structure, allowed top-level keys,
/// request ID, `params` object shape (when present), and `RequestMetaSchema`
/// fields before either missing-envelope diagnostics or modern dispatch.
pub(crate) fn validate_modern_jsonrpc_shape(message: &Value) -> Result<(), Value> {
    validate_request_id(message)?;
    let Some(obj) = message.as_object() else {
        return Err(invalid_message());
    };
    // Match SDK `echoableRequestId`: only echo a valid request ID when the
    // message actually carries a string `method`.
    if obj.get("method").and_then(Value::as_str).is_none() {
        return Err(invalid_message());
    }
    let id = echoable_request_id(message);
    let valid_outer = obj.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
        && has_only_jsonrpc_keys(obj, true);
    if !valid_outer {
        return Err(invalid_message_with_id(id));
    }
    if let Some(params) = obj.get("params") {
        let Some(params_obj) = params.as_object() else {
            return Err(invalid_message_with_id(id));
        };
        if let Some(meta) = params_obj.get("_meta") {
            let Some(meta_obj) = meta.as_object() else {
                return Err(invalid_message_with_id(id));
            };
            check_meta_fields(id, meta_obj)?;
        }
    }
    Ok(())
}

fn request_version(meta: Option<&Value>) -> Result<&str, Issue> {
    let Some(fields) = meta.and_then(Value::as_object) else {
        return Err(Issue::wrong_type("_meta", "object", meta));
    };
    for key in REQUIRED_META {
        if !fields.contains_key(key) {
            return Err(Issue::new(key, "missing"));
        }
    }
    let version = version_string(&fields[VERSION])?;
    if let Some(info) = fields.get(INFO) {
        check_client_info(info)?;
    }
    check_capabilities(&fields[CAPS])?;
    if let Some(level) = fields.get(LOG_LEVEL) {
        check_choice(
            level,
            LOG_LEVEL,
            &[
                "debug",
                "info",
                "notice",
                "warning",
                "error",
                "critical",
                "alert",
                "emergency",
            ],
        )?;
    }
    Ok(version)
}

fn version_string(value: &Value) -> Result<&str, Issue> {
    value
        .as_str()
        .ok_or_else(|| Issue::wrong_type(VERSION, "string", Some(value)))
}

pub(super) fn validate_modern_envelope(message: &Value) -> Result<&str, Value> {
    validate_modern_jsonrpc_shape(message)?;
    request_version(message.pointer("/params/_meta")).map_err(|issue| issue.response(message))
}

fn has_reserved_envelope_key(message: &Value) -> bool {
    message
        .pointer("/params/_meta")
        .and_then(Value::as_object)
        .is_some_and(|meta| {
            RESERVED_ENVELOPE_KEYS
                .iter()
                .any(|key| meta.contains_key(*key))
        })
}

/// SDK 2.0.0 pinned-modern codec `checkInboundEnvelope`: lifts any of the four
/// reserved envelope keys (`protocolVersion`, `clientInfo`, `clientCapabilities`,
/// `logLevel`) and validates `RequestMetaEnvelopeSchema` without re-running
/// opening-phase revision negotiation (any string `protocolVersion` passes once
/// the connection is pinned modern), aggregating issues and returning `-32602`
/// without `error.data`.
pub(super) fn validate_pinned_modern_envelope(message: &Value) -> Result<(), Value> {
    if !has_reserved_envelope_key(message) {
        return Err(jsonrpc::error(
            jsonrpc::request_id(message),
            -32602,
            &format!(
                "Request is missing the required _meta envelope for protocol revision {MODERN_PROTOCOL_VERSION} ({VERSION}, {CAPS})"
            ),
            None,
        ));
    }
    let fields = message
        .pointer("/params/_meta")
        .and_then(Value::as_object)
        .expect("has_reserved_envelope_key confirmed _meta is an object");
    let mut problems = Vec::new();
    match fields.get(VERSION) {
        Some(value) if value.is_string() => {}
        other => problems.push(format!(
            "{VERSION}: Invalid input: expected string, received {}",
            js_received(other)
        )),
    }
    if let Some(info) = fields.get(INFO) {
        if let Err(issue) = check_client_info(info) {
            problems.push(format!("{}: {}", issue.key, issue.problem));
        }
    }
    match fields.get(CAPS) {
        Some(caps) => {
            if let Err(issue) = check_capabilities(caps) {
                problems.push(format!("{}: {}", issue.key, issue.problem));
            }
        }
        None => problems.push(format!(
            "{CAPS}: Invalid input: expected object, received undefined"
        )),
    }
    if let Some(level) = fields.get(LOG_LEVEL) {
        if let Err(issue) = check_choice(
            level,
            LOG_LEVEL,
            &[
                "debug",
                "info",
                "notice",
                "warning",
                "error",
                "critical",
                "alert",
                "emergency",
            ],
        ) {
            problems.push(format!("{}: {}", issue.key, issue.problem));
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(jsonrpc::error(
            jsonrpc::request_id(message),
            -32602,
            &format!(
                "Invalid _meta envelope for protocol revision {MODERN_PROTOCOL_VERSION}: {}",
                problems.join("; ")
            ),
            None,
        ))
    }
}

/// SDK 2.0.0 stdio `tryServeListen`: validates the per-request envelope on
/// pinned-modern `subscriptions/listen` requests (returning `-32602` without
/// `error.data` on missing/malformed envelopes) and returns the claimed
/// protocol version for revision checking.
pub(super) fn validate_stdio_listen_envelope(message: &Value) -> Result<&str, Value> {
    if !jsonrpc::has_modern_envelope(message) {
        return Err(jsonrpc::error(
            jsonrpc::request_id(message),
            -32602,
            &format!(
                "Invalid _meta envelope: _meta: the per-request envelope is required on protocol revision {MODERN_PROTOCOL_VERSION}"
            ),
            None,
        ));
    }
    request_version(message.pointer("/params/_meta")).map_err(|issue| {
        jsonrpc::error(
            jsonrpc::request_id(message),
            -32602,
            &format!("Invalid _meta envelope: {}: {}", issue.key, issue.problem),
            None,
        )
    })
}

/// HTTP notifications may derive their revision from the header. Validate
/// JSON-RPC notification structure and shared request metadata before allowing
/// the header fallback. An explicit body claim must still be a string and
/// agree with the header.
pub(super) fn notification_version<'a>(
    message: &'a Value,
    header: Option<&'a str>,
) -> Result<&'a str, Value> {
    let valid_outer = message.as_object().is_some_and(|obj| {
        obj.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
            && obj.get("method").and_then(Value::as_str).is_some()
            && !obj.contains_key("id")
            && has_only_jsonrpc_keys(obj, false)
    });
    if !valid_outer {
        return Err(invalid_message());
    }
    check_notification_meta(message)?;
    let meta = message.pointer("/params/_meta");
    match meta.and_then(|meta| meta.get(VERSION)) {
        Some(value) => version_string(value),
        None => header.ok_or_else(|| Issue::new(VERSION, "missing")),
    }
    .map_err(|issue| issue.response(message))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Exercise decimal parsing, including the rounding boundary below 2^52.
    #[test]
    fn integral_decimal_request_id_remains_a_safe_integer() {
        let raw = r#"{
            "jsonrpc":"2.0", "id":4503599627370494.0, "method":"tools/list",
            "params":{"_meta":{
                "io.modelcontextprotocol/protocolVersion":"2026-07-28",
                "io.modelcontextprotocol/clientCapabilities":{}
            }}
        }"#;
        let message: Value = serde_json::from_str(raw).unwrap();
        assert_eq!(
            validate_modern_envelope(&message).unwrap(),
            MODERN_PROTOCOL_VERSION
        );
        assert_eq!(message["id"].as_f64(), Some(4503599627370494.0));
    }

    #[test]
    fn integral_decimal_progress_token_remains_a_safe_integer() {
        let raw = r#"{
            "jsonrpc":"2.0", "id":1, "method":"tools/list",
            "params":{"_meta":{
                "io.modelcontextprotocol/protocolVersion":"2026-07-28",
                "io.modelcontextprotocol/clientCapabilities":{},
                "progressToken":4503599627370494.0
            }}
        }"#;
        let message: Value = serde_json::from_str(raw).unwrap();
        assert_eq!(
            validate_modern_envelope(&message).unwrap(),
            MODERN_PROTOCOL_VERSION
        );
        assert_eq!(
            message["params"]["_meta"]["progressToken"].as_f64(),
            Some(4503599627370494.0)
        );
    }
}
