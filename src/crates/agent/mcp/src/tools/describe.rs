// SPDX-License-Identifier: GPL-3.0-or-later
//! The tools that list and describe metrics, nodes and functions. C: `mcp-tools-list-metadata.c`.

use nd_api::Caller;
use nd_api::endpoints::FunctionsEndpoint;
use nd_api::endpoints::{Describe, DescribeRequest, What};
use nd_api::names::ContextsOptions;
use nd_api::{Endpoint, Operation, Reply};
use serde_json::{Map, Value};

use crate::Run;
use crate::error::McpError;
use crate::params::{self, List, Params};
use crate::tools::keep::Keep;

const DEFAULT_WINDOW: (i64, i64) = (-3600, 0);
const DEFAULT_LIMIT: u64 = 50;
const MAX_LIMIT: u64 = 500;

type Texts = Result<Vec<String>, McpError>;

fn metrics(required: bool) -> List<'static> {
    List {
        name: "metrics",
        required,
        tool: Some("list_metrics"),
    }
}

fn nodes(required: bool) -> List<'static> {
    List {
        name: "nodes",
        required,
        tool: Some("list_nodes"),
    }
}

/// Bytes of memory that a byte of a parsed answer takes.
const PARSED_MEMORY: usize = 4;

/// The window and the limit of an answer, which every tool but `list_functions` takes.
fn frame(request: &mut DescribeRequest, arguments: &Params) -> Result<(), McpError> {
    (request.after, request.before) = params::window(arguments, DEFAULT_WINDOW, false)?;
    let limit = params::size(arguments, "cardinality_limit", DEFAULT_LIMIT, 1, MAX_LIMIT)?;
    request.limit = usize::try_from(limit).unwrap_or(usize::MAX);
    Ok(())
}

fn request(what: What, more: ContextsOptions) -> DescribeRequest {
    let mut request = DescribeRequest::new(what);
    request.options = more
        | ContextsOptions::MCP
        | ContextsOptions::RFC3339
        | ContextsOptions::LONG_JSON_KEYS
        | ContextsOptions::MINIFY;
    request
}

/// The members of an answer of the API that `keep` wants.
fn members(
    tool: &str,
    caller: &Caller<'_>,
    answer: Result<Reply, nd_api::ApiError>,
    keep: Keep,
) -> Result<Map<String, Value>, McpError> {
    let reply = answer.map_err(|error| McpError::api(tool, error))?;
    if reply.code != 200 {
        return Err(McpError::failed(format!(
            "Failed to fetch {tool}, query returned http error code {}",
            reply.code
        )));
    }
    // taken apart and written again, a list takes a few times the memory of its text
    super::room(tool, caller, reply.body.len().saturating_mul(PARSED_MEMORY))?;
    keep.object(&reply.body)
        .map_err(|_| McpError::failed(format!("Failed to fetch {tool}")))
}

fn describe(
    run: &Run<'_>,
    tool: &str,
    what: What,
    request: &DescribeRequest,
    keep: Keep,
) -> Result<Map<String, Value>, McpError> {
    let operation = Describe {
        what,
        view: run.deps().view.clone(),
    };
    let caller = run.caller(run.client.host.clone());
    members(tool, &caller, operation.run(&caller, request), keep)
}

fn texts(answer: Map<String, Value>) -> Texts {
    Ok(vec![Value::Object(answer).to_string()])
}

// The answers have the members that C's have.
const METRICS: Keep = Keep::Members(&[
    ("contexts", Keep::All),
    ("searches", Keep::All),
    ("info", Keep::All),
]);
const DETAILS: Keep = Keep::Members(&[("contexts", Keep::All), ("info", Keep::All)]);
/// The list is of names; what else is known of a node is for `get_nodes_details`.
const NODE_NAMES: Keep = Keep::Members(&[(
    "nodes",
    Keep::Members(&[
        ("machine_guid", Keep::All),
        ("node_id", Keep::All),
        ("hostname", Keep::All),
        ("relationship", Keep::All),
        ("connected", Keep::All),
    ]),
)]);
const NODES: Keep = Keep::Members(&[("nodes", Keep::All)]);
const FUNCTIONS: Keep = Keep::Members(&[("functions", Keep::All)]);

pub(super) fn list_metrics(run: &Run<'_>, arguments: &Params) -> Texts {
    const TOOL: &str = "list_metrics";
    let q = params::string(arguments, "q");
    let what = if q.is_some() {
        What::Search
    } else {
        What::Contexts
    };
    super::allow(
        run,
        TOOL,
        if q.is_some() {
            Endpoint::Search
        } else {
            Endpoint::Contexts
        },
    )?;
    let more = if q.is_some() {
        ContextsOptions::FAMILY
            | ContextsOptions::UNITS
            | ContextsOptions::TITLES
            | ContextsOptions::LABELS
            | ContextsOptions::INSTANCES
            | ContextsOptions::DIMENSIONS
    } else {
        ContextsOptions::empty()
    };
    let mut request = request(what, more);
    request.q = q.map(str::to_string);
    // the one tool where the metrics are a pattern
    request.scope_contexts = params::string(arguments, "metrics").map(str::to_string);
    request.scope_nodes = nodes(false).pattern(arguments)?;
    frame(&mut request, arguments)?;
    texts(describe(run, TOOL, what, &request, METRICS)?)
}

pub(super) fn metrics_details(run: &Run<'_>, arguments: &Params) -> Texts {
    const TOOL: &str = "get_metrics_details";
    super::allow(run, TOOL, Endpoint::Contexts)?;
    let mut request = request(
        What::Contexts,
        ContextsOptions::TITLES
            | ContextsOptions::INSTANCES
            | ContextsOptions::DIMENSIONS
            | ContextsOptions::LABELS
            | ContextsOptions::RETENTION
            | ContextsOptions::LIVENESS
            | ContextsOptions::FAMILY
            | ContextsOptions::UNITS,
    );
    request.scope_contexts = metrics(true).pattern(arguments)?;
    request.scope_nodes = nodes(false).pattern(arguments)?;
    frame(&mut request, arguments)?;
    texts(describe(run, TOOL, What::Contexts, &request, DETAILS)?)
}

pub(super) fn list_nodes(run: &Run<'_>, arguments: &Params) -> Texts {
    const TOOL: &str = "list_nodes";
    super::allow(run, TOOL, Endpoint::Nodes)?;
    let mut request = request(What::Nodes, ContextsOptions::empty());
    request.scope_contexts = metrics(false).pattern(arguments)?;
    // unlike elsewhere, here the nodes are a pattern
    request.scope_nodes = params::string(arguments, "nodes").map(str::to_string);
    frame(&mut request, arguments)?;
    texts(describe(run, TOOL, What::Nodes, &request, NODE_NAMES)?)
}

pub(super) fn nodes_details(run: &Run<'_>, arguments: &Params) -> Texts {
    const TOOL: &str = "get_nodes_details";
    super::allow(run, TOOL, Endpoint::Nodes)?;
    super::allow(run, TOOL, Endpoint::NodeInstances)?;
    let mut request = request(What::Nodes, ContextsOptions::empty());
    request.scope_contexts = metrics(false).pattern(arguments)?;
    request.scope_nodes = nodes(true).pattern(arguments)?;
    frame(&mut request, arguments)?;

    // C answers both sections in one walk; here they are two answers, joined node by node
    let mut answer = describe(run, TOOL, What::Nodes, &request, NODES)?;
    let with_instances = describe(run, TOOL, What::NodeInstances, &request, NODES)?;
    let instances = |guid: &Value| {
        with_instances
            .get("nodes")?
            .as_array()?
            .iter()
            .find(|node| node.get("machine_guid") == Some(guid))?
            .get("instances")
            .cloned()
    };
    if let Some(Value::Array(list)) = answer.get_mut("nodes") {
        for node in list.iter_mut().filter_map(Value::as_object_mut) {
            if let Some(found) = node.get("machine_guid").and_then(instances) {
                node.insert("instances".into(), found);
            }
        }
    }
    texts(answer)
}

pub(super) fn list_functions(run: &Run<'_>, arguments: &Params) -> Texts {
    const TOOL: &str = "list_functions";
    super::allow(run, TOOL, Endpoint::Functions)?;
    let mut request = request(What::Functions, ContextsOptions::empty());
    request.scope_nodes = nodes(true).pattern(arguments)?;
    let operation =
        FunctionsEndpoint::new(run.deps().view.clone(), run.deps().functions.nodes.clone());
    let caller = run.caller(run.client.host.clone());
    let answer = operation.run(&caller, &request);
    texts(members(TOOL, &caller, answer, FUNCTIONS)?)
}
