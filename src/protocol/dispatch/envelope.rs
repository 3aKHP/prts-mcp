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

/// ECMA-262 `OrdinaryOwnPropertyKeys` ordering for JSON object keys:
/// canonical array-index keys (`0 <= n < 2^32 - 1`, no leading zeros) first in
/// ascending numeric order, followed by remaining string keys in map order.
fn js_ordered_entries(map: &serde_json::Map<String, Value>) -> Vec<(&String, &Value)> {
    let mut array_indices: Vec<(u32, &String, &Value)> = Vec::new();
    let mut others: Vec<(&String, &Value)> = Vec::new();
    for (k, v) in map {
        let is_canonical_index = k == "0"
            || (!k.starts_with('0')
                && k.bytes().all(|b| b.is_ascii_digit())
                && k.parse::<u32>().ok().is_some_and(|n| n < u32::MAX));
        if is_canonical_index {
            let idx = k.parse::<u32>().expect("checked u32 array index");
            array_indices.push((idx, k, v));
        } else {
            others.push((k, v));
        }
    }
    array_indices.sort_unstable_by_key(|(idx, _, _)| *idx);
    let mut ordered = Vec::with_capacity(map.len());
    ordered.extend(array_indices.into_iter().map(|(_, k, v)| (k, v)));
    ordered.extend(others);
    ordered
}

fn check_record_map(caps: &Value, key: &str) -> Result<(), Issue> {
    if let Some(value) = caps.get(key) {
        let entries = value
            .as_object()
            .ok_or_else(|| Issue::wrong_type(&format!("{CAPS}.{key}"), "record", Some(value)))?;
        for (name, entry) in js_ordered_entries(entries) {
            if !entry.is_object() {
                let bounded = bounded_path_segment(name);
                return Err(Issue::wrong_type(
                    &format!("{CAPS}.{key}.{bounded}"),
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

/// Upper bounds on collected schema validation diagnostics so a large
/// adversarial request within the 2 MiB HTTP body limit cannot amplify into
/// unbounded allocations or multi-hundred-megabyte error serialization.
const MAX_VALIDATION_ISSUES: usize = 64;
const MAX_VALIDATION_ISSUE_BYTES: usize = 16 * 1024;
const MAX_PATH_SEGMENT_BYTES: usize = 256;
const LOG_LEVELS: [&str; 8] = [
    "debug",
    "info",
    "notice",
    "warning",
    "error",
    "critical",
    "alert",
    "emergency",
];

fn bounded_path_segment(segment: &str) -> String {
    if segment.len() <= MAX_PATH_SEGMENT_BYTES {
        return segment.to_owned();
    }
    let mut end = MAX_PATH_SEGMENT_BYTES;
    while end > 0 && !segment.is_char_boundary(end) {
        end -= 1;
    }
    let mut truncated = String::with_capacity(end + 3);
    truncated.push_str(&segment[..end]);
    truncated.push('…');
    truncated
}

struct IssueCollector {
    issues: Vec<Value>,
    approx_bytes: usize,
    truncated: bool,
}

impl IssueCollector {
    fn new() -> Self {
        Self {
            issues: Vec::new(),
            approx_bytes: 0,
            truncated: false,
        }
    }

    fn is_full(&self) -> bool {
        self.truncated
            || self.issues.len() >= MAX_VALIDATION_ISSUES
            || self.approx_bytes >= MAX_VALIDATION_ISSUE_BYTES
    }

    fn push(&mut self, issue: Value) {
        if self.is_full() {
            return;
        }
        let len = serde_json::to_string(&issue).map_or(128, |s| s.len());
        if self.approx_bytes.saturating_add(len) > MAX_VALIDATION_ISSUE_BYTES {
            self.truncated = true;
            if self.issues.is_empty() {
                self.issues.push(json!({
                    "code": "custom",
                    "path": [],
                    "message": "Invalid input: validation diagnostics exceeded size budget",
                }));
            }
            return;
        }
        self.approx_bytes = self.approx_bytes.saturating_add(len);
        self.issues.push(issue);
    }

    fn is_empty(&self) -> bool {
        self.issues.is_empty()
    }
}

fn push_type_issue(
    issues: &mut IssueCollector,
    path: Vec<Value>,
    expected: &str,
    value: Option<&Value>,
) {
    if issues.is_full() {
        return;
    }
    issues.push(json!({
        "expected": expected,
        "code": "invalid_type",
        "path": path,
        "message": format!(
            "Invalid input: expected {expected}, received {}",
            js_received(value)
        ),
    }));
}

fn push_choice_issue(issues: &mut IssueCollector, path: Vec<Value>, choices: &[&str]) {
    if issues.is_full() {
        return;
    }
    issues.push(json!({
        "code": "invalid_value",
        "values": choices,
        "path": path,
        "message": format!(r#"Invalid option: expected one of "{}""#, choices.join(r#""|""#)),
    }));
}

fn path_with(base: &[Value], segment: Value) -> Vec<Value> {
    let mut path = Vec::with_capacity(base.len() + 1);
    path.extend_from_slice(base);
    path.push(segment);
    path
}

fn collect_string_field(
    issues: &mut IssueCollector,
    parent: &Value,
    base: &[Value],
    key: &str,
    required: bool,
) {
    if issues.is_full() {
        return;
    }
    let value = parent.get(key);
    if (required || value.is_some()) && !value.is_some_and(Value::is_string) {
        push_type_issue(issues, path_with(base, json!(key)), "string", value);
    }
}

fn collect_bool_field(issues: &mut IssueCollector, parent: &Value, base: &[Value], key: &str) {
    if issues.is_full() {
        return;
    }
    if let Some(value) = parent.get(key).filter(|v| !v.is_boolean()) {
        push_type_issue(issues, path_with(base, json!(key)), "boolean", Some(value));
    }
}

fn collect_record_map(issues: &mut IssueCollector, parent: &Value, base: &[Value], key: &str) {
    if issues.is_full() {
        return;
    }
    let Some(value) = parent.get(key) else { return };
    let field_path = path_with(base, json!(key));
    let Some(map) = value.as_object() else {
        push_type_issue(issues, field_path, "record", Some(value));
        return;
    };
    for (entry_key, entry_val) in js_ordered_entries(map) {
        if issues.is_full() {
            break;
        }
        if !entry_val.is_object() {
            // Preserve exact string record keys (e.g. `"org.example/a"`, `"0"`)
            // as single string path segments rather than splitting on `.`,
            // capping pathological multi-kilobyte keys before cloning.
            push_type_issue(
                issues,
                path_with(&field_path, Value::String(bounded_path_segment(entry_key))),
                "record",
                Some(entry_val),
            );
        }
    }
}

fn collect_object<'a>(
    issues: &mut IssueCollector,
    value: Option<&'a Value>,
    path: &[Value],
    expected: &str,
) -> Option<&'a Value> {
    if issues.is_full() {
        return None;
    }
    let value = value?;
    if !value.is_object() {
        push_type_issue(issues, path.to_vec(), expected, Some(value));
        return None;
    }
    Some(value)
}

fn collect_icon_issues(issues: &mut IssueCollector, icon: &Value, base: &[Value]) {
    if issues.is_full() {
        return;
    }
    if !icon.is_object() {
        push_type_issue(issues, base.to_vec(), "object", Some(icon));
        return;
    }
    collect_string_field(issues, icon, base, "src", true);
    collect_string_field(issues, icon, base, "mimeType", false);
    if let Some(sizes) = icon.get("sizes") {
        let sizes_path = path_with(base, json!("sizes"));
        if let Some(arr) = sizes.as_array() {
            for (i, size) in arr.iter().enumerate() {
                if issues.is_full() {
                    break;
                }
                if !size.is_string() {
                    push_type_issue(
                        issues,
                        path_with(&sizes_path, json!(i)),
                        "string",
                        Some(size),
                    );
                }
            }
        } else {
            push_type_issue(issues, sizes_path, "array", Some(sizes));
        }
    }
    if let Some(theme) = icon.get("theme") {
        let choices = ["light", "dark"];
        if !theme.as_str().is_some_and(|s| choices.contains(&s)) {
            push_choice_issue(issues, path_with(base, json!("theme")), &choices);
        }
    }
}

fn collect_client_info_issues(issues: &mut IssueCollector, info: &Value, base: &[Value]) {
    if issues.is_full() {
        return;
    }
    if !info.is_object() {
        push_type_issue(issues, base.to_vec(), "object", Some(info));
        return;
    }
    collect_string_field(issues, info, base, "name", true);
    collect_string_field(issues, info, base, "title", false);
    if let Some(icons) = info.get("icons") {
        let icons_path = path_with(base, json!("icons"));
        if let Some(arr) = icons.as_array() {
            for (i, icon) in arr.iter().enumerate() {
                if issues.is_full() {
                    break;
                }
                collect_icon_issues(issues, icon, &path_with(&icons_path, json!(i)));
            }
        } else {
            push_type_issue(issues, icons_path, "array", Some(icons));
        }
    }
    collect_string_field(issues, info, base, "version", true);
    collect_string_field(issues, info, base, "websiteUrl", false);
    collect_string_field(issues, info, base, "description", false);
}

fn collect_capabilities_issues(
    issues: &mut IssueCollector,
    caps: &Value,
    base: &[Value],
    include_tasks: bool,
) {
    if issues.is_full() {
        return;
    }
    if !caps.is_object() {
        push_type_issue(issues, base.to_vec(), "object", Some(caps));
        return;
    }
    collect_record_map(issues, caps, base, "experimental");
    let sampling_path = path_with(base, json!("sampling"));
    if let Some(sampling) = collect_object(issues, caps.get("sampling"), &sampling_path, "object") {
        let ctx_path = path_with(&sampling_path, json!("context"));
        collect_object(issues, sampling.get("context"), &ctx_path, "record");
        let tools_path = path_with(&sampling_path, json!("tools"));
        collect_object(issues, sampling.get("tools"), &tools_path, "record");
    }
    if let Some(elicit) = caps.get("elicitation") {
        let elicit_path = path_with(base, json!("elicitation"));
        if elicit.is_object() {
            if let Some(form) = elicit.get("form") {
                let form_path = path_with(&elicit_path, json!("form"));
                if form.is_object() {
                    collect_bool_field(issues, form, &form_path, "applyDefaults");
                } else {
                    // SDK models FormElicitationCapabilitySchema as
                    // z.intersection(z.object({ applyDefaults? }), JSONObjectSchema).
                    push_type_issue(issues, form_path.clone(), "object", Some(form));
                    push_type_issue(issues, form_path, "record", Some(form));
                }
            }
            let url_path = path_with(&elicit_path, json!("url"));
            collect_object(issues, elicit.get("url"), &url_path, "record");
        } else {
            // SDK models ElicitationCapabilitySchema as
            // z.intersection(z.object({ form?, url? }), JSONObjectSchema.optional()).
            push_type_issue(issues, elicit_path.clone(), "object", Some(elicit));
            push_type_issue(issues, elicit_path, "record", Some(elicit));
        }
    }
    let roots_path = path_with(base, json!("roots"));
    if let Some(roots) = collect_object(issues, caps.get("roots"), &roots_path, "object") {
        collect_bool_field(issues, roots, &roots_path, "listChanged");
    }
    if include_tasks {
        let tasks_path = path_with(base, json!("tasks"));
        if let Some(tasks) = collect_object(issues, caps.get("tasks"), &tasks_path, "object") {
            let list_path = path_with(&tasks_path, json!("list"));
            collect_object(issues, tasks.get("list"), &list_path, "record");
            let cancel_path = path_with(&tasks_path, json!("cancel"));
            collect_object(issues, tasks.get("cancel"), &cancel_path, "record");
            let reqs_path = path_with(&tasks_path, json!("requests"));
            if let Some(reqs) = collect_object(issues, tasks.get("requests"), &reqs_path, "object")
            {
                let t_sampling_path = path_with(&reqs_path, json!("sampling"));
                if let Some(t_sampling) =
                    collect_object(issues, reqs.get("sampling"), &t_sampling_path, "object")
                {
                    let cm_path = path_with(&t_sampling_path, json!("createMessage"));
                    collect_object(issues, t_sampling.get("createMessage"), &cm_path, "record");
                }
                let t_elicit_path = path_with(&reqs_path, json!("elicitation"));
                if let Some(t_elicit) =
                    collect_object(issues, reqs.get("elicitation"), &t_elicit_path, "object")
                {
                    let cr_path = path_with(&t_elicit_path, json!("create"));
                    collect_object(issues, t_elicit.get("create"), &cr_path, "record");
                }
            }
        }
    }
    collect_record_map(issues, caps, base, "extensions");
}

/// SDK 2.0.0 `isInitializeRequest` (`InitializeRequestSchema`): validates
/// `method == "initialize"` and `params` containing string `protocolVersion`,
/// valid `capabilities` (including legacy `tasks`), and valid `clientInfo`,
/// collecting bounded nested field errors with structured path segments and
/// Zod issue codes.
pub(crate) fn validate_legacy_initialize_payload(message: &Value) -> Result<(), String> {
    if jsonrpc::method_of(message) != Some("initialize") {
        return Err(super::format_zod_issues(&[json!({
            "code": "invalid_value",
            "values": ["initialize"],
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
    let mut issues = IssueCollector::new();
    if !params.get("protocolVersion").is_some_and(Value::is_string) {
        issues.push(super::zod_type_issue(
            "string",
            &["params", "protocolVersion"],
            js_received(params.get("protocolVersion")),
        ));
    }
    let caps_path = vec![json!("params"), json!("capabilities")];
    match params.get("capabilities") {
        None => push_type_issue(&mut issues, caps_path, "object", None),
        Some(caps) => collect_capabilities_issues(&mut issues, caps, &caps_path, true),
    }
    let info_path = vec![json!("params"), json!("clientInfo")];
    match params.get("clientInfo") {
        None => push_type_issue(&mut issues, info_path, "object", None),
        Some(info) => collect_client_info_issues(&mut issues, info, &info_path),
    }
    if issues.is_empty() {
        Ok(())
    } else {
        Err(super::format_zod_issues(&issues.issues))
    }
}

/// Allocation-free boolean check for established-session duplicate-initialize
/// preflight: short-circuits on non-`initialize` methods before validating.
pub(crate) fn is_legacy_initialize_payload(message: &Value) -> bool {
    if jsonrpc::method_of(message) != Some("initialize") {
        return false;
    }
    if validate_modern_jsonrpc_shape(message).is_err() {
        return false;
    }
    let Some(params) = message.get("params").and_then(Value::as_object) else {
        return false;
    };
    params.get("protocolVersion").is_some_and(Value::is_string)
        && params.get("capabilities").is_some_and(|c| {
            check_capabilities(c).is_ok()
                && c.get("tasks")
                    .is_none_or(|t| check_legacy_tasks_capability(t).is_ok())
        })
        && params
            .get("clientInfo")
            .is_some_and(|i| check_client_info(i).is_ok())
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
    let mut issues = IssueCollector::new();
    if !fields.get(VERSION).is_some_and(Value::is_string) {
        push_type_issue(
            &mut issues,
            vec![json!(VERSION)],
            "string",
            fields.get(VERSION),
        );
    }
    if let Some(info) = fields.get(INFO) {
        collect_client_info_issues(&mut issues, info, &[json!(INFO)]);
    }
    let caps_path = vec![json!(CAPS)];
    match fields.get(CAPS) {
        Some(caps) => collect_capabilities_issues(&mut issues, caps, &caps_path, false),
        None => push_type_issue(&mut issues, caps_path, "object", None),
    }
    if let Some(level) = fields.get(LOG_LEVEL) {
        if !level.as_str().is_some_and(|s| LOG_LEVELS.contains(&s)) {
            push_choice_issue(&mut issues, vec![json!(LOG_LEVEL)], &LOG_LEVELS);
        }
    }
    if issues.is_empty() {
        Ok(())
    } else {
        let joined = issues
            .issues
            .iter()
            .filter_map(|issue| issue.get("message").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("; ");
        Err(jsonrpc::error(
            jsonrpc::request_id(message),
            -32602,
            &format!(
                "Invalid _meta envelope for protocol revision {MODERN_PROTOCOL_VERSION}: {joined}"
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

    #[test]
    fn legacy_initialize_collects_all_nested_issues_with_structured_paths() {
        let msg = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {
                    "extensions": {
                        "org.example/a": 1,
                        "0": 2
                    }
                },
                "clientInfo": {
                    "icons": [
                        { "src": "https://example.com/i.png", "theme": "blue" }
                    ]
                }
            }
        });
        let raw_err = validate_legacy_initialize_payload(&msg).unwrap_err();
        let issues: Vec<Value> = serde_json::from_str(&raw_err).unwrap();

        // Both missing `name` and missing `version` under `clientInfo` are reported.
        assert!(issues
            .iter()
            .any(|i| i["path"] == json!(["params", "clientInfo", "name"])
                && i["code"] == "invalid_type"
                && i["expected"] == "string"));
        assert!(issues
            .iter()
            .any(|i| i["path"] == json!(["params", "clientInfo", "version"])
                && i["code"] == "invalid_type"
                && i["expected"] == "string"));

        // Dotted and numeric record keys remain intact single string path segments.
        assert!(issues.iter().any(|i| {
            i["path"] == json!(["params", "capabilities", "extensions", "org.example/a"])
        }));
        assert!(issues
            .iter()
            .any(|i| { i["path"] == json!(["params", "capabilities", "extensions", "0"]) }));

        // Invalid icon theme preserves `invalid_value`, allowed `values`, and numeric array index.
        assert!(issues.iter().any(|i| {
            i["path"] == json!(["params", "clientInfo", "icons", 0, "theme"])
                && i["code"] == "invalid_value"
                && i["values"] == json!(["light", "dark"])
        }));
    }

    #[test]
    fn legacy_initialize_elicitation_intersection_emits_object_and_record_issues() {
        for (caps, expected_path) in [
            (
                json!({ "elicitation": 22 }),
                json!(["params", "capabilities", "elicitation"]),
            ),
            (
                json!({ "elicitation": { "form": 22 } }),
                json!(["params", "capabilities", "elicitation", "form"]),
            ),
        ] {
            let msg = json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-11-25",
                    "capabilities": caps,
                    "clientInfo": { "name": "c", "version": "1" }
                }
            });
            let raw_err = validate_legacy_initialize_payload(&msg).unwrap_err();
            let issues: Vec<Value> = serde_json::from_str(&raw_err).unwrap();
            assert_eq!(issues.len(), 2);
            assert_eq!(issues[0]["path"], expected_path);
            assert_eq!(issues[0]["expected"], "object");
            assert_eq!(issues[1]["path"], expected_path);
            assert_eq!(issues[1]["expected"], "record");
        }
    }

    #[test]
    fn legacy_initialize_validation_diagnostics_are_bounded() {
        let large_icons = vec![json!(1); 10_000];
        let msg = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "c", "version": "1", "icons": large_icons }
            }
        });
        let raw_err = validate_legacy_initialize_payload(&msg).unwrap_err();
        let issues: Vec<Value> = serde_json::from_str(&raw_err).unwrap();
        assert_eq!(issues.len(), MAX_VALIDATION_ISSUES);
        assert!(
            raw_err.len() < 32 * 1024,
            "bounded diagnostics must stay small, got {} bytes",
            raw_err.len()
        );
    }

    #[test]
    fn legacy_initialize_large_record_key_respects_byte_budget() {
        let huge_key = "k".repeat(1024 * 1024);
        let mut extensions = serde_json::Map::new();
        extensions.insert(huge_key, json!(1));
        let msg = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": { "extensions": extensions },
                "clientInfo": { "name": "c", "version": "1" }
            }
        });
        let raw_err = validate_legacy_initialize_payload(&msg).unwrap_err();
        let issues: Vec<Value> = serde_json::from_str(&raw_err).unwrap();
        assert_eq!(issues.len(), 1);
        assert!(
            raw_err.len() <= MAX_VALIDATION_ISSUE_BYTES,
            "single large record key must stay within byte budget, got {} bytes",
            raw_err.len()
        );
    }

    #[test]
    fn modern_envelope_bounds_large_record_keys_and_uses_js_property_order() {
        let huge_key = "k".repeat(1024 * 1024);
        let mut huge_ext = serde_json::Map::new();
        huge_ext.insert(huge_key, json!(1));
        let msg = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/list",
            "params": {
                "_meta": {
                    VERSION: MODERN_PROTOCOL_VERSION,
                    CAPS: { "extensions": huge_ext }
                }
            }
        });
        let err = validate_modern_envelope(&msg).unwrap_err();
        let serialized = serde_json::to_string(&err).unwrap();
        assert!(
            serialized.len() < 2048,
            "modern envelope diagnostic must bound large keys, got {} bytes",
            serialized.len()
        );

        let ordered_msg = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {
                "_meta": {
                    VERSION: MODERN_PROTOCOL_VERSION,
                    CAPS: {
                        "extensions": {
                            "org.example/a": 1,
                            "10": 2,
                            "2": 3,
                            "0": false
                        }
                    }
                }
            }
        });
        let err = validate_modern_envelope(&ordered_msg).unwrap_err();
        assert_eq!(
            err["error"]["data"]["envelope"]["key"],
            format!("{CAPS}.extensions.0")
        );

        let legacy_init = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {
                    "extensions": {
                        "org.example/a": 1,
                        "10": 2,
                        "2": 3,
                        "0": false
                    }
                },
                "clientInfo": { "name": "c", "version": "1" }
            }
        });
        let raw_err = validate_legacy_initialize_payload(&legacy_init).unwrap_err();
        let issues: Vec<Value> = serde_json::from_str(&raw_err).unwrap();
        let keys: Vec<&str> = issues
            .iter()
            .map(|i| i["path"][3].as_str().unwrap())
            .collect();
        assert_eq!(keys, vec!["0", "2", "10", "org.example/a"]);
    }
}
