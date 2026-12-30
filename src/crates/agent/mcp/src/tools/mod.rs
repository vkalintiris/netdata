// SPDX-License-Identifier: GPL-3.0-or-later
//! The tools: their list, who may call them, and their answers. C: `mcp-tools.c`.

mod alerts;
mod describe;
pub(crate) mod function;
mod keep;
mod query;
mod schema;
mod weights;

use nd_api::{Caller, Endpoint, Watch, authorize, of};
use nd_http::Acl;
use nd_http::route::ApiVersion;
use serde_json::{Value, json};

use crate::error::McpError;
use crate::params::Params;
use crate::rpc::Outcome;
use crate::{Pending, Run};

/// The names, titles, texts and schemas, as C lists them.
const TOOLS: &str = include_str!("tools.json");

pub(crate) fn list() -> Value {
    serde_json::from_str(TOOLS).unwrap_or_default()
}

pub(crate) fn call(run: &Run<'_>, params: &Params) -> Outcome<Pending> {
    // what is wrong with the request is an error of the protocol; what goes wrong in a tool is its result, which
    // the model sees and can correct itself by
    let (tool, arguments) = match requested(params) {
        Ok(requested) => requested,
        Err(error) => return Outcome::Done(Err(error)),
    };
    let progress = params
        .get("_meta")
        .and_then(|meta| meta.get("progressToken"));
    match start(run, tool, arguments, progress) {
        Ok(Started::Done(texts)) => Outcome::Done(Ok(result(texts, None))),
        Ok(Started::Pending(pending)) => Outcome::Pending(pending),
        Err(error) => Outcome::Done(Ok(failure(&error))),
    }
}

enum Started {
    Done(Vec<String>),
    Pending(Pending),
}

/// The tool that is asked for, and its arguments as they were sent.
fn requested(params: &Params) -> Result<(&'static Value, Params), McpError> {
    let Some(name) = params.get("name") else {
        return Err(McpError::invalid_params(
            "Missing required parameter 'name'",
        ));
    };
    let Some(name) = name.as_str() else {
        return Err(McpError::invalid_params(
            "Parameter 'name' must be a string",
        ));
    };
    let Some(tool) = schema::tool(name) else {
        return Err(McpError::invalid_params(format!("Unknown tool: {name}")));
    };
    let arguments = match params.get("arguments") {
        None | Some(Value::Null) => Params::new(),
        Some(Value::Object(arguments)) => arguments.clone(),
        Some(_) => return Err(McpError::invalid_params("'arguments' must be an object")),
    };
    Ok((tool, arguments))
}

fn start(
    run: &Run<'_>,
    tool: &Value,
    mut arguments: Params,
    progress: Option<&Value>,
) -> Result<Started, McpError> {
    schema::conform(tool, &mut arguments)?;
    let name = tool["name"].as_str().unwrap_or_default();
    let texts = match name {
        "list_metrics" => describe::list_metrics(run, &arguments),
        "get_metrics_details" => describe::metrics_details(run, &arguments),
        "list_nodes" => describe::list_nodes(run, &arguments),
        "list_functions" => describe::list_functions(run, &arguments),
        "get_nodes_details" => describe::nodes_details(run, &arguments),
        "execute_function" => {
            let answer = function::execute(run, &arguments, progress)?;
            return Ok(Started::Pending(Box::pin(async move {
                Ok(match answer.await {
                    Ok((texts, next_cursor)) => result(texts, next_cursor),
                    Err(error) => failure(&error),
                })
            })));
        }
        "query_metrics" => query::query_metrics(run, &arguments),
        "find_correlated_metrics" => weights::find(run, &arguments, weights::Find::Correlated),
        "find_anomalous_metrics" => weights::find(run, &arguments, weights::Find::Anomalous),
        "find_unstable_metrics" => weights::find(run, &arguments, weights::Find::Unstable),
        "list_raised_alerts" => alerts::list(run, &arguments, true),
        "list_running_alerts" => alerts::list(run, &arguments, false),
        "list_alert_transitions" => alerts::transitions(run, &arguments),
        _ => {
            return Err(McpError::failed(format!("{name} is not available")));
        }
    }?;
    Ok(Started::Done(texts))
}

/// The result of a tool that could not do what it was asked.
fn failure(error: &McpError) -> Value {
    let mut result = result(vec![error.text().to_string()], None);
    result["isError"] = true.into();
    result
}

fn result(texts: Vec<String>, next_cursor: Option<String>) -> Value {
    let content: Vec<Value> = texts
        .into_iter()
        .map(|text| json!({"type": "text", "text": text}))
        .collect();
    let mut result = json!({"content": content});
    if let Some(cursor) = next_cursor {
        result["nextCursor"] = cursor.into();
    }
    result
}

/// Refuses a caller whose user may not ask the same of the API. The access lists were those of MCP: whoever opens
/// it to an address opens all tools to it, as in C.
pub(crate) fn allow(run: &Run<'_>, tool: &str, endpoint: Endpoint) -> Result<(), McpError> {
    let Some(route) = of(ApiVersion::V3, endpoint) else {
        return Err(McpError::failed(format!("{tool} is not available")));
    };
    authorize(&route.rule, Acl::ALL_FEATURES, &run.client.auth)
        .map_err(|error| McpError::api(tool, error))
}

/// Takes room for an answer of `bytes` bytes, as the API does for what grows with what the agent stores.
pub(crate) fn room(tool: &str, caller: &Caller<'_>, bytes: usize) -> Result<(), McpError> {
    let watch = Watch::new(caller);
    watch.besides(bytes);
    watch.finish(()).map_err(|error| McpError::api(tool, error))
}
