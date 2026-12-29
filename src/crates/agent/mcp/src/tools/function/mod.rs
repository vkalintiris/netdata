// SPDX-License-Identifier: GPL-3.0-or-later
//! `execute_function`: runs a function of a node and makes its answer small enough for a model.
//! C: `mcp-tools-execute-function.c`.

mod filter;
mod info;
mod requirements;
mod table;

use nd_api::endpoints::FunctionCalls;
use nd_api::{Endpoint, Host};
use nd_functions::{Access, Request, gone_when, is_dyncfg_command};
use nd_http::AuthMethod;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::Run;
use crate::error::McpError;
use crate::params::{self, Params};
pub(crate) use info::InfoCache;
use info::{Info, MAX_NAME, Pagination};

const TOOL: &str = "execute_function";
const DEFAULT_TIMEOUT: u64 = 60;
const INFO_TIMEOUT: i32 = 10;
const MAX_TIMEOUT: u64 = 3600;
const MAX_SELECTED_COLUMNS: usize = 100;

/// The arguments of a call, checked.
struct Call {
    node: String,
    function: String,
    timeout_s: i32,
    after: i64,
    before: i64,
    /// Where a page of a log starts; 0 for none.
    anchor: u64,
    limit: usize,
    direction: Option<&'static str>,
    query: Option<String>,
    columns: Vec<String>,
    sort_column: Option<String>,
    descending: bool,
    conditions: Vec<filter::Condition>,
}

fn limit_of(value: u64) -> usize {
    usize::try_from(value).unwrap_or(usize::MAX)
}

fn parse(arguments: &Params) -> Result<Call, McpError> {
    let needed = |name: &str| {
        params::string(arguments, name)
            .map(str::to_string)
            .ok_or_else(|| McpError::bad_request(format!("Missing required parameter '{name}'")))
    };
    let text = |name: &str| params::given(arguments, name).and_then(Value::as_str);
    let array = |name: &str| params::given(arguments, name).and_then(Value::as_array);

    let node = needed("node")?;
    let function = needed("function")?;
    let timeout = params::timeout(arguments, DEFAULT_TIMEOUT, 1, MAX_TIMEOUT)?;
    let (after, before) = params::window(arguments, (0, 0), true)?;
    let anchor = text("cursor").and_then(|c| c.parse().ok()).unwrap_or(0);
    let limit = limit_of(params::size(arguments, "limit", 0, 0, u64::MAX)?);
    let direction = match text("direction") {
        None => None,
        Some("forward") => Some("forward"),
        Some("backward") => Some("backward"),
        Some(other) => {
            return Err(McpError::bad_request(format!(
                "Invalid direction: '{other}'. Valid options are 'forward' or 'backward'."
            )));
        }
    };
    let query = params::string(arguments, "q").map(str::to_string);

    let columns = array("columns").map(Vec::as_slice).unwrap_or_default();
    if columns.len() > MAX_SELECTED_COLUMNS {
        return Err(McpError::bad_request(format!(
            "Too many columns requested. Maximum is {MAX_SELECTED_COLUMNS}."
        )));
    }
    let columns = columns
        .iter()
        .filter_map(|c| c.as_str().map(str::to_string))
        .collect();
    let sort_column = params::string(arguments, "sort_column").map(str::to_string);
    let descending = match text("sort_order") {
        None => true,
        Some(order) if order.eq_ignore_ascii_case("desc") => true,
        Some(order) if order.eq_ignore_ascii_case("asc") => false,
        Some(order) => {
            return Err(McpError::bad_request(format!(
                "Invalid sort_order: '{order}'. Valid options are 'asc' or 'desc'."
            )));
        }
    };
    let mut conditions = filter::parse(array("conditions").map(Vec::as_slice).unwrap_or_default())?;
    if let Some(query) = &query {
        if conditions.len() >= filter::MAX_CONDITIONS {
            return Err(McpError::bad_request(format!(
                "Too many search criteria. Cannot add full-text search query on top of {} existing conditions. \
                 Maximum is {}.",
                conditions.len(),
                filter::MAX_CONDITIONS
            )));
        }
        conditions.push(filter::Condition::full_text(query));
    }

    Ok(Call {
        node,
        function,
        timeout_s: i32::try_from(timeout).unwrap_or(i32::MAX),
        after,
        before,
        anchor,
        limit,
        direction,
        query,
        columns,
        sort_column,
        descending,
        conditions,
    })
}

/// Who calls, as plugins and children are told; the API writes the same, without saying that it is MCP.
fn source(run: &Run<'_>) -> String {
    let client = run.client;
    let auth = &client.auth;
    let method = match auth.method {
        AuthMethod::None => "none",
        AuthMethod::Cloud => "NC",
        AuthMethod::Bearer => "api-bearer",
        AuthMethod::God => "god",
    };
    let role = if auth.method == AuthMethod::God {
        "god"
    } else {
        auth.role.name()
    };
    let mut source = format!(
        "method={method},role={role},permissions=0x{:x}",
        auth.access
    );
    let account = (!auth.account_id.is_nil()).then(|| auth.account_id.simple().to_string());
    for (name, value) in [
        ("user", auth.user_name.as_str()),
        ("account", account.as_deref().unwrap_or_default()),
        ("ip", &client.ip),
        ("forwarded_for", &client.forwarded_for),
    ] {
        if !value.is_empty() {
            source = source + "," + name + "=" + value;
        }
    }
    source + ",modelcontextprotocol"
}

/// Waits for a function on behalf of the client.
struct Waiting<'a, 'r> {
    run: &'a Run<'r>,
    /// What the client gave to be told the progress of.
    token: Option<&'a Value>,
    told: std::sync::atomic::AtomicU64,
}

impl nd_functions::Caller for Waiting<'_, '_> {
    fn progress(&self, done: u64, all: u64) {
        let Some(token) = self.token else {
            return;
        };
        // the protocol wants each notification to be further than the one before
        if self
            .told
            .fetch_max(done, std::sync::atomic::Ordering::Relaxed)
            >= done
        {
            return;
        }
        let notification = json!({
            "jsonrpc": "2.0",
            "method": "notifications/progress",
            "params": {"progressToken": token, "progress": done, "total": all},
        });
        (self.run.notify)(notification.to_string());
    }

    async fn gone(&self) {
        let gone = self.run.gone;
        gone_when(gone).await;
    }
}

struct Runner<'a, 'r> {
    run: &'a Run<'r>,
    calls: &'a FunctionCalls,
    host: std::sync::Arc<nd_functions::HostFunctions>,
    source: String,
}

impl Runner<'_, '_> {
    fn call(
        &self,
        command: &str,
        timeout_s: i32,
        payload: Option<Vec<u8>>,
        token: Option<&Value>,
    ) -> nd_functions::Reply {
        let transaction = Uuid::new_v4();
        let request = Request {
            command: command.as_bytes(),
            source: self.source.as_bytes(),
            access: Access(self.run.client.auth.access),
            timeout_s,
            allow_restricted: false,
            transaction: Some(transaction),
            payload,
        };
        let waiting = Waiting {
            run: self.run,
            token,
            told: Default::default(),
        };
        self.calls
            .runtime
            .block_on(self.calls.functions.call(&self.host, request, &waiting))
    }

    fn info(&self, node: Uuid, function: &str) -> Result<std::sync::Arc<Info>, McpError> {
        let failed = |why: String| McpError::failed(format!("Failed to get function info: {why}"));
        if function.len() > MAX_NAME {
            return Err(failed(format!(
                "Function name is longer than {MAX_NAME} bytes"
            )));
        }
        let key = (node, self.run.client.auth.access, function.to_string());
        self.run.server.info.get(key, || {
            let reply = self.call(&format!("{function} info"), INFO_TIMEOUT, None, None);
            if reply.status != 200 {
                return Err(failed(format!("HTTP {}", reply.status)));
            }
            serde_json::from_slice(&reply.body)
                .map(|answer| Info::parse(&answer))
                .map_err(|_| failed("Failed to parse JSON response".into()))
        })
    }
}

/// A selection as the words of a command have it.
fn words(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| item.as_str().unwrap_or_default())
            .collect::<Vec<_>>()
            .join(","),
        _ => String::new(),
    }
}

/// The command and the payload that a function of this kind takes.
fn request(
    call: &Call,
    info: &Info,
    selections: Option<&Map<String, Value>>,
) -> (String, Option<Vec<u8>>) {
    let pagination = info.pagination.enabled && call.anchor > 0;
    let last = info.last && call.limit > 0;
    if info.post {
        let mut payload = Map::new();
        if info.timeframe && call.after != 0 {
            payload.insert("after".into(), call.after.into());
        }
        if info.timeframe && call.before != 0 {
            payload.insert("before".into(), call.before.into());
        }
        if pagination {
            payload.insert(info.pagination.key.clone(), call.anchor.into());
        }
        if last {
            payload.insert("last".into(), call.limit.into());
        }
        if let Some(direction) = call.direction.filter(|_| info.direction) {
            payload.insert("direction".into(), direction.into());
        }
        if let Some(query) = call.query.as_deref().filter(|_| info.query) {
            payload.insert("query".into(), query.into());
        }
        if info.data_only {
            payload.insert("data_only".into(), true.into());
        }
        if info.slice {
            payload.insert("slice".into(), true.into());
        }
        // a function may refuse a key it does not take, so an empty object is not sent
        let chosen: Map<String, Value> = selections
            .into_iter()
            .flatten()
            .filter_map(|(key, value)| {
                let list: Vec<&str> = match value {
                    Value::String(text) => vec![text],
                    Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
                    _ => return None,
                };
                Some((key.clone(), json!(list)))
            })
            .collect();
        if !chosen.is_empty() {
            payload.insert("selections".into(), chosen.into());
        }
        let payload = Value::Object(payload).to_string().into_bytes();
        return (call.function.clone(), Some(payload));
    }

    let Some(selections) = selections else {
        return (call.function.clone(), None);
    };
    let mut command = vec![call.function.clone()];
    if info.timeframe {
        command.push(format!("after:{}", call.after));
        command.push(format!("before:{}", call.before));
    }
    if pagination {
        command.push(format!("{}:{}", info.pagination.key, call.anchor));
    }
    if last {
        command.push(format!("last:{}", call.limit));
    }
    if let Some(direction) = call.direction.filter(|_| info.direction) {
        command.push(format!("direction:{direction}"));
    }
    if let Some(query) = call.query.as_deref().filter(|_| info.query) {
        command.push(format!("query:{query}"));
    }
    if info.data_only {
        command.push("data_only:true".into());
    }
    if info.slice {
        command.push("slice:true".into());
    }
    command.extend(
        selections
            .iter()
            .filter(|(_, value)| !value.is_null())
            .map(|(key, value)| format!("{key}:{}", words(value))),
    );
    (command.join(" "), None)
}

fn find_node(run: &Run<'_>, node: &str) -> Option<std::sync::Arc<Host>> {
    let nodes = &run.deps().data.agents;
    nodes
        .by_hostname(node)
        .or_else(|| nodes.by_guid(node))
        .or_else(|| nodes.by_node_id(node))
}

pub(super) fn execute(
    run: &Run<'_>,
    arguments: &Params,
    token: Option<&Value>,
) -> Result<(Vec<String>, Option<String>), McpError> {
    super::allow(run, TOOL, Endpoint::Function)?;
    let call = parse(arguments)?;
    let Some(node) = find_node(run, &call.node) else {
        return Err(McpError::not_found(format!(
            "Node not found: {}",
            call.node
        )));
    };

    // before anything of the function is asked or told; the node is named as the caller named it
    let denied = || {
        McpError::failed(format!(
            "You are not authorized to execute function '{}' on node '{}'.",
            call.function, call.node
        ))
    };
    let calls = &run.deps().functions;
    let host = calls.nodes.of(&node.machine_guid).ok_or_else(denied)?;
    host.authorize(
        call.function.as_bytes(),
        Access(run.client.auth.access),
        false,
    )
    .map_err(|_| denied())?;
    if is_dyncfg_command(call.function.as_bytes()) {
        return Err(McpError::bad_request(
            "Dynamic configuration is not available through MCP.",
        ));
    }

    let runner = Runner {
        run,
        calls,
        host,
        source: source(run),
    };
    let info = runner.info(node.machine_guid, &call.function)?;
    let selections = match arguments.get("selections") {
        None | Some(Value::Null) => None,
        Some(Value::Object(selections)) => Some(selections),
        Some(_) => {
            return Err(McpError::bad_request(
                "The 'selections' parameter must be an object with key-value pairs where values are arrays of strings",
            ));
        }
    };
    if let Some(told) = requirements::violations(&call, &info, selections) {
        return Ok((vec![told], None));
    }

    let (command, payload) = request(&call, &info, selections);
    let reply = runner.call(&command, call.timeout_s, payload, token);
    if reply.status != 200 {
        return Err(McpError::failed(format!(
            "Failed to execute function '{command}' on node '{}', http error code {} ({}):\n```json\n{}\n```",
            call.node,
            reply.status,
            reason(reply.status),
            String::from_utf8_lossy(&reply.body)
        )));
    }
    let pagination: &Pagination = &info.pagination;
    let answer = table::process(&String::from_utf8_lossy(&reply.body), &call, pagination);
    Ok((answer.texts, answer.next_cursor))
}

fn reason(status: u16) -> &'static str {
    match status {
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        412 => "Precondition Failed",
        413 => "Content Too Large",
        499 => "Client Closed Request",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Unknown",
    }
}
