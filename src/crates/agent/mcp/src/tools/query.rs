// SPDX-License-Identifier: GPL-3.0-or-later
//! `query_metrics`: one context, the dimensions that are named. C: `mcp-tools-query-metrics.c`.

use nd_api::data::{AnswerOptions as _, DataRequest, Options, Scope};
use nd_api::endpoints::Data;
use nd_api::names::options;
use nd_api::{Endpoint, Operation, TimeWindow};
use nd_http::route::ApiVersion;
use nd_query::{Aggregation, GroupBy, Pass, TimeGrouping};
use nd_timegroup::{Comparison, Condition, Operand};
use serde_json::Value;

use crate::Run;
use crate::error::{Code, McpError};
use crate::params::{self, List, Params};

const DEFAULT_WINDOW: (i64, i64) = (-3600, 0);
const MAX_POINTS: u64 = 1000;
const DEFAULT_LIMIT: u64 = 10;
const MAX_LIMIT: u64 = 1000;
const MAX_TIMEOUT: u64 = 3600;

/// What the schema offers; aliases are accepted too.
const TIME_GROUPS: &[&str] = &[
    "average",
    "min",
    "max",
    "sum",
    "incremental-sum",
    "median",
    "trimmed-mean",
    "trimmed-median",
    "percentile",
    "stddev",
    "coefficient-of-variation",
    "ema",
    "des",
    "percentage-of-samples",
    "countif",
    "percentage-of-time",
    "number-of-flaps",
    "number-of-times",
    "extremes",
    "latest",
];
/// The offered groupings whose options C requires to be a number.
const NUMERIC: &[&str] = &["percentile", "trimmed-mean", "trimmed-median"];
const AGGREGATIONS: &[&str] = &["sum", "min", "max", "extremes", "average", "percentage"];

const AGGREGATION_WARNING: &str = "⚠️ WARNING: Potentially Misleading Aggregation\n\n\
You are using 'average' aggregation without including 'dimension' in group_by. \
This means different metric types are being averaged together, which rarely produces meaningful results.\n\n\
For example:\n\
- For CPU metrics: averaging user, system, idle, wait states together\n\
- For network metrics: averaging in/out traffic together\n\
- For disk I/O: averaging reads and writes together\n\n\
Check the 'aggregated' field in view.dimensions to see how many time-series were combined. \
Values greater than 1 indicate multiple different metrics were averaged together.\n\n\
Consider using:\n\
- 'sum' aggregation for additive metrics\n\
- Include 'dimension' in group_by (e.g., 'instance,dimension')\n\
- Review the summary section to understand what's being aggregated";

const INSTANCE_NOTICE: &str = "⚠️ Instance Usage Notice: Instance filtering/grouping behavior varies by collector type:\n\n\
- **Stable instances** (systemd services, cgroups): Instance names are typically stable and match their labels. \
Filtering by instance works reliably.\n\n\
- **Dynamic instances** (Kubernetes pods, containers, processes): Instance names often contain random IDs or session identifiers. \
Each restart creates a new instance. For these, filtering/grouping by labels is recommended to see the complete picture across all instances.\n\n\
- **Detecting restarts**: Grouping by labels and examining instance counts can reveal restart patterns - \
multiple instances with the same labels but different names often indicate restarts or scaling events.\n\n\
Best practice: Check if your target system uses stable or dynamic instances. When in doubt, group by labels for comprehensive data, \
then examine instance patterns for additional insights.";

fn invalid_enum(name: &str, values: &[&str]) -> McpError {
    McpError::invalid_params(format!(
        "Invalid value for parameter '{name}'. Use one of: '{}'.",
        values.join("', '")
    ))
}

/// A parameter that has no default.
fn required(arguments: &Params, name: &str, what: &str) -> Result<(), McpError> {
    match params::given(arguments, name) {
        Some(_) => Ok(()),
        None => Err(McpError::bad_request(format!(
            "Missing required parameter '{name}'. {what}"
        ))),
    }
}

/// A bare number, as `percentile` and the trimmed methods read their options.
fn is_number(text: &str) -> bool {
    !text.trim_start().starts_with(['=', ':'])
        && matches!(
            Condition::parse(text),
            Ok(Condition {
                comparison: Comparison::Equal,
                operand: Operand::Number(_)
            })
        )
}

fn time_group(arguments: &Params) -> Result<(TimeGrouping, Aggregation), McpError> {
    let word = |name: &str| params::string(arguments, name).filter(|text| !text.contains('\0'));
    let name = word("time_group").unwrap_or_default();
    let group = word("time_group")
        .and_then(TimeGrouping::from_name)
        .ok_or_else(|| invalid_enum("time_group", TIME_GROUPS))?;
    let aggregation = word("aggregation")
        .filter(|a| *a == "avg" || AGGREGATIONS.contains(a))
        .map(Aggregation::parse)
        .ok_or_else(|| invalid_enum("aggregation", AGGREGATIONS))?;

    let numeric = NUMERIC.contains(&name);
    // a `null` counts as given here: C refuses it where it reads the options
    match arguments.get("time_group_options") {
        None | Some(Value::Null) if name == "percentile" => {
            return Err(McpError::bad_request(
                "Missing required parameter 'time_group_options' when using time_group='percentile'. You must specify \
                 a percentage value between 0-100 (e.g., '95' for 95th percentile).",
            ));
        }
        Some(value) if numeric => {
            if !value
                .as_str()
                .is_some_and(|text| !text.contains('\0') && is_number(text))
            {
                return Err(McpError::invalid_params(format!(
                    "Parameter 'time_group_options' must be a string containing a finite number when using \
                     time_group='{name}'."
                )));
            }
        }
        Some(value) if group.is_condition() => {
            let Value::String(condition) = value else {
                return Err(McpError::invalid_params(format!(
                    "Parameter 'time_group_options' must be a valid condition string when using time_group='{name}'."
                )));
            };
            if condition.contains('\0') || Condition::parse(condition).is_err() {
                return Err(McpError::invalid_params(format!(
                    "Invalid condition in parameter 'time_group_options' when using time_group='{name}'."
                )));
            }
        }
        _ => {}
    }
    Ok((group, aggregation))
}

/// Adds what the model is to do to the message about a list.
fn explained(error: McpError, more: &str) -> McpError {
    McpError::bad_request(format!("{} {more}", error.message))
}

fn list(arguments: &Params, name: &str, tool: &str) -> Result<Option<String>, McpError> {
    List {
        name,
        required: false,
        tool: Some(tool),
    }
    .pattern(arguments)
}

fn needed(arguments: &Params, name: &str) -> Result<Vec<String>, McpError> {
    List {
        name,
        required: true,
        tool: None,
    }
    .names(arguments)
}

pub(super) fn query_metrics(run: &Run<'_>, arguments: &Params) -> Result<Vec<String>, McpError> {
    const TOOL: &str = "query_metrics";
    super::allow(run, TOOL, Endpoint::Data)?;

    let Some(context) = params::string(arguments, "metric") else {
        return Err(McpError::bad_request(
            "Missing required parameter 'metric'. Use the 'list_metrics' tool to discover available metrics/contexts.",
        ));
    };
    if params::is_pattern(context) {
        return Err(McpError::bad_request(
            "The 'context' parameter must be an exact context name, not a pattern. Wildcards or pattern separators \
             are not supported. Use the list_metrics tool to discover exact context names.",
        ));
    }
    required(
        arguments,
        "after",
        "This parameter defines the start time for your query (Unix epoch timestamp in seconds, or negative value \
         relative to 'before', or RFC3339 datetime string).",
    )?;
    required(
        arguments,
        "before",
        "This parameter defines the end time for your query (Unix epoch timestamp in seconds, or negative value \
         relative to now, or RFC3339 datetime string).",
    )?;
    required(
        arguments,
        "points",
        "This parameter defines how many data points to return in your result set (e.g., 60 for minute-level \
         granularity in an hour).",
    )?;
    required(
        arguments,
        "time_group",
        "This parameter defines how to aggregate data points over time (e.g., 'average', 'min', 'max', 'sum').",
    )?;
    required(
        arguments,
        "aggregation",
        "This parameter defines the function to use when aggregating metrics (e.g., 'sum', 'min', 'max', \
         'average').",
    )?;
    required(
        arguments,
        "cardinality_limit",
        "This parameter limits the number of items returned to keep response sizes manageable (default: 10).",
    )?;
    let (time_group, aggregation) = time_group(arguments)?;

    let nodes = list(arguments, "nodes", "list_nodes")?;
    let instances = list(arguments, "instances", "get_metrics_details")?;
    let dimensions = needed(arguments, "dimensions").map_err(|error| {
        explained(
            error,
            "You must explicitly list every dimension you want to query. Use the 'get_metrics_details' tool to \
             discover available dimensions for the context.",
        )
    })?;
    let labels = params::labels(arguments, "get_metrics_details")?;
    let (after, before) = params::window(arguments, DEFAULT_WINDOW, false)?;
    let points = params::size(arguments, "points", 0, 0, u64::MAX)?;
    let limit = params::size(arguments, "cardinality_limit", DEFAULT_LIMIT, 1, MAX_LIMIT)?;
    if points < 1 {
        return Err(McpError::bad_request(format!(
            "Too few data points requested: {points}. The minimum allowed is 1 point."
        )));
    }
    if points > MAX_POINTS {
        return Err(McpError::bad_request(format!(
            "Too many data points requested: {points}. The maximum allowed is 1000 points. Please reduce the \
             'points' parameter value to 1000 or less.\nThis limit helps reduce response size and save context space \
             when used with AI assistants."
        )));
    }
    let timeout = params::timeout(arguments, 0, 0, MAX_TIMEOUT)?;
    let tiers = run.deps().data.tier_count();
    let tier = params::size(arguments, "tier", u64::MAX, 0, u64::MAX)?;
    let tier = usize::try_from(tier).ok().filter(|tier| *tier < tiers);

    let mut by = GroupBy::parse(&needed(arguments, "group_by").map_err(|error| {
        explained(
            error,
            "This parameter defines how to group metrics. Valid values are: 'dimension', 'instance', 'node', \
             'label', and they can be combined, e.g. [\"dimension\", \"node\"].",
        )
    })?
    .join("|"));
    let keys: Vec<String> = params::string(arguments, "group_by_label")
        .map(|keys| {
            keys.split([',', '|'])
                .filter(|key| !key.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if !keys.is_empty() {
        by |= GroupBy::LABEL;
    }
    if by.is_empty() {
        by = GroupBy::DIMENSION;
    }

    let mut request = DataRequest::new(ApiVersion::V3);
    request.scope = Scope {
        nodes,
        contexts: Some(context.to_string()),
        instances: instances.clone(),
        dimensions: None,
        labels,
    };
    request.select.dimensions = Some(dimensions.join("|"));
    request.window = TimeWindow {
        after,
        before,
        points: usize::try_from(points).unwrap_or(usize::MAX),
    };
    request.timeout_ms = timeout * 1000;
    request.time_group = time_group;
    request.time_group_options = params::string(arguments, "time_group_options")
        .unwrap_or_default()
        .to_string();
    request.tier = tier;
    request.options = params::string(arguments, "options")
        .map(options)
        .unwrap_or_else(Options::empty)
        | Options::ABSOLUTE
        | Options::JSON_WRAP
        | Options::VIRTUAL_POINTS
        | Options::UNALIGNED
        | Options::NONZERO
        | Options::MINIFY
        | Options::MINIMAL_STATS
        | Options::LONG_JSON_KEYS
        | Options::MCP_INFO
        | Options::RFC3339
        | Options::CARDINALITY_LIMIT_ALL;
    if tier.is_some() {
        request.options |= Options::SELECTED_TIER;
    }
    request.group_by = Some([
        Pass {
            by,
            labels: keys,
            aggregation,
        },
        Pass::default(),
    ]);
    request.cardinality_limit = usize::try_from(limit).unwrap_or(usize::MAX);

    let failed = |code: u16| {
        let what = match code {
            400 => "bad request parameters",
            404 => "metric/context not found",
            503 | 504 => "timeout or service unavailable",
            500 => "internal server error",
            _ => "unknown error",
        };
        McpError::new(
            Code::Internal,
            format!(
                "Failed to execute query: {what} (http error code: {code}). The context '{context}' might not exist, \
                 or no data is available for the specified time range."
            ),
        )
    };
    let caller = run.caller(run.client.host.clone());
    let reply = match Data(run.deps().data.clone()).run(&caller, &request) {
        Ok(reply) if reply.code == 200 => reply,
        Ok(reply) => return Err(failed(reply.code)),
        Err(nd_api::ApiError::Text { code, .. } | nd_api::ApiError::Json { code, .. }) => {
            return Err(failed(code));
        }
        Err(nd_api::ApiError::Timeout) => return Err(failed(504)),
        Err(error) => return Err(McpError::api(TOOL, error)),
    };

    let mut texts = vec![String::from_utf8_lossy(&reply.body).into_owned()];
    if dimensions.len() > 1
        && aggregation == Aggregation::Average
        && !by.contains(GroupBy::DIMENSION)
    {
        texts.push(AGGREGATION_WARNING.to_string());
    }
    if instances.is_some() || by.contains(GroupBy::INSTANCE) {
        texts.push(INSTANCE_NOTICE.to_string());
    }
    Ok(texts)
}

#[cfg(test)]
mod tests {
    use std::mem::discriminant;

    use nd_timegroup::{OptionKind, TimeGrouping};
    use serde_json::Value;

    use super::{NUMERIC, TIME_GROUPS};

    /// The list that the model sees is written by hand, and so is the one that refuses the others.
    #[test]
    fn time_groupings_offered() {
        let tools: Value = serde_json::from_str(include_str!("tools.json")).unwrap();
        let tool = tools
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "query_metrics")
            .unwrap();
        let schema = &tool["inputSchema"]["properties"]["time_group"]["enum"];
        let schema: Vec<&str> = schema
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(schema, TIME_GROUPS);

        let offered: Vec<TimeGrouping> = TIME_GROUPS
            .iter()
            .map(|name| TimeGrouping::from_name(name).expect(name))
            .collect();
        // a grouping is offered itself, or another percentage of its method is
        for &(name, grouping) in TimeGrouping::NAMES {
            let method = discriminant(&grouping.traits().method);
            assert!(
                offered
                    .iter()
                    .any(|o| discriminant(&o.traits().method) == method),
                "{name} is not offered"
            );
        }
        // `median` takes a percentage too, and C does not look at its options
        for (name, grouping) in TIME_GROUPS.iter().zip(offered) {
            let percentage = grouping.traits().method.options() == OptionKind::Percentage;
            assert_eq!(
                NUMERIC.contains(name),
                percentage && *name != "median",
                "{name}"
            );
        }
    }
}
