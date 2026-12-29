// SPDX-License-Identifier: GPL-3.0-or-later
//! The methods of the protocol. C: `mcp.c` and the files of its namespaces.

use serde_json::{Value, json};

use crate::error::{Code, McpError};
use crate::params::Params;
use crate::rpc::Outcome;
use crate::rpc::Request;
use crate::tools;
use crate::{Pending, Run};

const OLDEST_VERSION: &str = "2024-11-05";
const LATEST_VERSION: &str = "2025-03-26";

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

const INSTRUCTIONS: &str = include_str!("instructions.txt");

pub(crate) fn dispatch(run: &Run<'_>, request: &Request<'_>) -> Outcome<Pending> {
    if request.method == "tools/call" {
        return tools::call(run, &request.params());
    }
    Outcome::Done(answer(run, request))
}

fn answer(run: &Run<'_>, request: &Request<'_>) -> Result<Value, McpError> {
    let method = request.method;
    if method.is_empty() {
        return Err(McpError::invalid_params("Empty method name"));
    }
    let params = request.params();
    match method.split_once('/') {
        _ if method == "notifications/initialized" => Ok(json!({})),
        Some(("tools", "list")) => Ok(json!({"tools": tools::list()})),
        Some(("tools", other)) => Err(unsupported("tools", other, "'list' and 'call' methods")),
        Some(("resources", name)) => resources(name, &params),
        Some(("prompts", "list")) => Ok(json!({"prompts": []})),
        Some(("prompts", name)) => Err(not_implemented("prompts", name)),
        Some(("logging", "setLevel")) => set_level(&params),
        Some(("logging", other)) => Err(unsupported("logging", other, "'setLevel' method")),
        Some(("completion", "complete")) => complete(&params),
        Some(("completion", other)) => Err(unsupported("completion", other, "'complete' method")),
        _ if method == "initialize" => Ok(initialize(run, &params)),
        _ if method == "ping" => Ok(json!({})),
        _ => Err(McpError::not_found(format!("Method '{method}' not found"))),
    }
}

fn unsupported(namespace: &str, method: &str, defined: &str) -> McpError {
    McpError::new(
        Code::NotImplemented,
        format!(
            "Method '{namespace}/{method}' not supported. The MCP specification only defines {defined}."
        ),
    )
}

fn not_implemented(namespace: &str, method: &str) -> McpError {
    McpError::new(
        Code::NotImplemented,
        format!("Method '{namespace}/{method}' not implemented yet"),
    )
}

fn initialize(run: &Run<'_>, params: &Params) -> Value {
    let version = match params.get("protocolVersion") {
        None => OLDEST_VERSION,
        Some(asked) if asked == OLDEST_VERSION => OLDEST_VERSION,
        Some(_) => LATEST_VERSION,
    };
    let agent = if run.deps().data.agents.all().len() > 1 {
        "a Netdata Parent Server hosting metrics and logs for multiple nodes"
    } else {
        "Netdata on a standalone server"
    };
    let mut capabilities = json!({
        "tools": {"listChanged": false, "asyncExecution": true, "batchExecution": true},
        "resources": {"listChanged": true, "subscribe": true},
        "prompts": {"listChanged": false},
        "notifications": {"push": true, "subscription": true},
        "logging": {},
    });
    if version == LATEST_VERSION {
        capabilities["completions"] = json!({});
    }
    json!({
        "protocolVersion": version,
        "serverInfo": {"name": "Netdata", "version": run.deps().version},
        "capabilities": capabilities,
        "instructions": INSTRUCTIONS.replace("{AGENT}", agent),
        "_meta": {},
    })
}

fn resources(method: &str, params: &Params) -> Result<Value, McpError> {
    match method {
        "list" => Ok(json!({"resources": []})),
        "templates/list" => Ok(json!({"resourceTemplates": []})),
        "read" => Err(match params.get("uri").and_then(Value::as_str) {
            None => McpError::invalid_params("Missing 'uri' parameter"),
            Some(uri) => McpError::not_found(format!("Unknown resource URI: {uri}")),
        }),
        "subscribe" | "unsubscribe" => Err(McpError::new(Code::NotImplemented, "")),
        other => Err(not_implemented("resources", other)),
    }
}

/// The level is checked and not kept: the server sends no log messages, as C's does not.
fn set_level(params: &Params) -> Result<Value, McpError> {
    let Some(level) = params.get("level") else {
        return Err(McpError::bad_request("Missing required parameter 'level'"));
    };
    match level.as_str() {
        None => Err(McpError::bad_request("Parameter 'level' must be a string")),
        Some("") => Err(McpError::bad_request("Log level cannot be empty")),
        Some(level) if LOG_LEVELS.contains(&level) => Ok(json!({})),
        Some(level) => Err(McpError::bad_request(format!(
            "Invalid log level: '{level}'. Valid values are: {}",
            LOG_LEVELS.join(", ")
        ))),
    }
}

/// The same three words whatever is asked, as C answers.
fn complete(params: &Params) -> Result<Value, McpError> {
    let missing = |name: &str| {
        Err(McpError::bad_request(format!(
            "Missing required parameter '{name}'"
        )))
    };
    let Some(argument) = params.get("argument") else {
        return missing("argument");
    };
    if params.get("ref").is_none() {
        return missing("ref");
    }
    for name in ["name", "value"] {
        if argument.get(name).is_none() {
            return missing(&format!("argument.{name}"));
        }
    }
    Ok(
        json!({"completion": {"values": ["option1", "option2", "option3"], "hasMore": false, "total": 3}}),
    )
}
