// SPDX-License-Identifier: GPL-3.0-or-later
//! The tools: their list, who may call them, and their answers. C: `mcp-tools.c`.

mod alerts;
mod describe;
pub(crate) mod function;
mod query;
mod weights;

use nd_api::{Endpoint, authorize, of};
use nd_http::route::ApiVersion;
use serde_json::{Value, json};

use crate::Run;
use crate::error::McpError;
use crate::params::Params;

/// The names, titles, texts and schemas, as C lists them.
const TOOLS: &str = include_str!("tools.json");

pub(crate) fn list() -> Value {
    serde_json::from_str(TOOLS).unwrap_or_default()
}

pub(crate) fn call(run: &Run<'_>, params: &Params) -> Result<Value, McpError> {
    let Some(name) = params.get("name") else {
        return Err(McpError::bad_request("Missing required parameter 'name'"));
    };
    let Some(name) = name.as_str() else {
        return Err(McpError::bad_request("Parameter 'name' must be a string"));
    };
    // arguments that are not an object name no parameter
    let arguments = params
        .get("arguments")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let progress = params
        .get("_meta")
        .and_then(|meta| meta.get("progressToken"));
    let mut next_cursor = None;
    let texts = match name {
        "list_metrics" => describe::list_metrics(run, &arguments),
        "get_metrics_details" => describe::metrics_details(run, &arguments),
        "list_nodes" => describe::list_nodes(run, &arguments),
        "list_functions" => describe::list_functions(run, &arguments),
        "get_nodes_details" => describe::nodes_details(run, &arguments),
        "execute_function" => {
            function::execute(run, &arguments, progress).map(|(texts, cursor)| {
                next_cursor = cursor;
                texts
            })
        }
        "query_metrics" => query::query_metrics(run, &arguments),
        "find_correlated_metrics" => weights::find(run, &arguments, weights::Find::Correlated),
        "find_anomalous_metrics" => weights::find(run, &arguments, weights::Find::Anomalous),
        "find_unstable_metrics" => weights::find(run, &arguments, weights::Find::Unstable),
        "list_raised_alerts" => alerts::list(run, &arguments, true),
        "list_running_alerts" => alerts::list(run, &arguments, false),
        "list_alert_transitions" => alerts::transitions(run, &arguments),
        _ => {
            return Err(McpError::bad_request(format!("Unknown tool: {name}")));
        }
    }?;
    let content: Vec<Value> = texts
        .into_iter()
        .map(|text| json!({"type": "text", "text": text}))
        .collect();
    let mut result = json!({"content": content});
    if let Some(cursor) = next_cursor {
        result["nextCursor"] = cursor.into();
    }
    Ok(result)
}

/// Refuses a caller that could not ask the same of the API.
pub(crate) fn allow(run: &Run<'_>, tool: &str, endpoint: Endpoint) -> Result<(), McpError> {
    let Some(route) = of(ApiVersion::V3, endpoint) else {
        return Err(McpError::failed(format!("{tool} is not available")));
    };
    authorize(&route.rule, run.client.acl, &run.client.auth)
        .map_err(|error| McpError::api(tool, error))
}
