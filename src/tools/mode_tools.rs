//! Argument validation and dispatch for the gamemode directory tools.

use serde_json::{json, Value};

use super::output::ToolOutcome;
use super::zodish::{validation_error, Args};
use super::{AppHandle, DispatchResult};
use crate::domain::modes;

pub fn list_modes(app: &AppHandle, arguments: &Value) -> DispatchResult {
    let mut args = Args::new(arguments);
    let path = args.string("path");
    let limit = args.int_default("limit", 1, Some(200), 50);
    let offset = args.int_default("offset", 0, Some(9_007_199_254_740_991), 0);
    if let Err(joined) = args.finish() {
        return DispatchResult::Outcome(ToolOutcome::error_text(validation_error(
            "list_modes",
            &joined,
        )));
    }
    let view = match super::snapshot_for_tool(app) {
        Ok(view) => view,
        Err(error) => return DispatchResult::RpcError(-32603, error),
    };
    let outcome = match modes::list_modes(&view, path.as_deref(), limit as usize, offset as u64) {
        Ok(data) => ToolOutcome {
            summary_override: data.warning_summary(),
            ..ToolOutcome::structured(modes::render_mode_listing(&data), json!(data))
        },
        Err(text) => ToolOutcome::text(text),
    };
    DispatchResult::Outcome(outcome)
}

pub fn get_mode_entry(app: &AppHandle, arguments: &Value) -> DispatchResult {
    let mut args = Args::new(arguments);
    let path = args.required_string("path");
    if let Err(joined) = args.finish() {
        return DispatchResult::Outcome(ToolOutcome::error_text(validation_error(
            "get_mode_entry",
            &joined,
        )));
    }
    let view = match super::snapshot_for_tool(app) {
        Ok(view) => view,
        Err(error) => return DispatchResult::RpcError(-32603, error),
    };
    let outcome = match modes::get_mode_entry(&view, &path.expect("required_string ok")) {
        Ok(data) => ToolOutcome::structured(modes::render_mode_entry(&data), json!(data)),
        Err(text) => ToolOutcome::text(text),
    };
    DispatchResult::Outcome(outcome)
}
