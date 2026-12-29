// SPDX-License-Identifier: GPL-3.0-or-later
//! The tools about alerts. C: `mcp-tools-list-metadata.c` and `mcp-tools-alert-transitions.c`.

use nd_api::Endpoint;

use crate::Run;
use crate::alerts::{AlertsQuestion, TransitionsQuestion};
use crate::error::McpError;
use crate::params::{self, List, Params};

const LIMIT: u64 = 200;
const TRANSITIONS_LIMIT: u64 = 100;
const MAX_LIMIT: u64 = 500;
const DEFAULT_WINDOW: (i64, i64) = (-3600, 0);

type Texts = Result<Vec<String>, McpError>;

fn text(tool: &str, answer: Result<Vec<u8>, nd_api::ApiError>) -> Texts {
    let answer = answer.map_err(|error| McpError::api(tool, error))?;
    let answer = String::from_utf8(answer)
        .map_err(|_| McpError::failed(format!("Failed to fetch {tool}")))?;
    Ok(vec![answer])
}

fn count(value: u64) -> usize {
    usize::try_from(value).unwrap_or(usize::MAX)
}

pub(super) fn list(run: &Run<'_>, arguments: &Params, raised: bool) -> Texts {
    let tool = if raised {
        "list_raised_alerts"
    } else {
        "list_running_alerts"
    };
    super::allow(run, tool, Endpoint::Alerts)?;
    let names = |name, tool| {
        List {
            name,
            required: false,
            tool: Some(tool),
        }
        .pattern(arguments)
    };
    let contexts = names("metrics", "list_metrics")?;
    let nodes = names("nodes", "list_nodes")?;
    let (after, before) = if raised {
        (0, 0)
    } else {
        params::window(arguments, DEFAULT_WINDOW, false)?
    };
    let question = AlertsQuestion {
        raised,
        nodes,
        contexts,
        alerts: params::string(arguments, "alerts").map(str::to_string),
        after,
        before,
        limit: count(params::size(
            arguments,
            "cardinality_limit",
            LIMIT,
            1,
            MAX_LIMIT,
        )?),
    };
    let caller = run.caller(run.client.host.clone());
    text(tool, run.deps().alerts.list(&caller, &question))
}

/// An array of exact names, `|` between them.
fn facet(arguments: &Params, name: &str) -> Result<Option<String>, McpError> {
    List {
        name,
        required: false,
        tool: None,
    }
    .pattern(arguments)
}

/// The `nextCursor` of the answer before. It has three parts; health reads them, and refuses what it cannot.
fn cursor(arguments: &Params) -> Result<Option<String>, McpError> {
    let Some(value) = params::given(arguments, "cursor") else {
        return Ok(None);
    };
    match value.as_str() {
        Some("") => Ok(None),
        Some(text) if text.split('.').count() == 3 => Ok(Some(text.to_string())),
        _ => Err(McpError::bad_request("Invalid cursor value")),
    }
}

pub(super) fn transitions(run: &Run<'_>, arguments: &Params) -> Texts {
    const TOOL: &str = "list_alert_transitions";
    super::allow(run, TOOL, Endpoint::AlertTransitions)?;
    let status = List {
        name: "status",
        required: true,
        tool: None,
    }
    .pattern(arguments)
    .map_err(|error| {
        McpError::bad_request(format!(
            "{} You must select at least one alert status to filter by.",
            error.message
        ))
    })?;
    let (after, before) = params::window(arguments, DEFAULT_WINDOW, false)?;
    let question = TransitionsQuestion {
        status,
        nodes: facet(arguments, "nodes")?,
        classifications: facet(arguments, "classifications")?,
        types: facet(arguments, "types")?,
        components: facet(arguments, "components")?,
        roles: facet(arguments, "roles")?,
        alerts: facet(arguments, "alerts")?,
        instances: facet(arguments, "instances")?,
        contexts: facet(arguments, "metrics")?,
        after,
        before,
        last: count(params::size(
            arguments,
            "cardinality_limit",
            TRANSITIONS_LIMIT,
            1,
            MAX_LIMIT,
        )?),
        cursor: cursor(arguments)?,
        timeout_ms: params::timeout(arguments, 60, 1, 3600)? * 1000,
    };
    let caller = run.caller(run.client.host.clone());
    text(TOOL, run.deps().alerts.transitions(&caller, &question))
}
