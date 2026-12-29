// SPDX-License-Identifier: GPL-3.0-or-later
//! `contexts`, `q`, `nodes`, `node_instances`, `info`, `versions` and `stream_path` of v2 and v3: one walk over the
//! nodes and their contexts, of which each endpoint shows its sections. C: `api_v2_contexts.c`.

mod agents;
mod contexts;
mod facts;
mod node;
mod request;
mod search;
mod walk;

use std::sync::Arc;
use std::time::Instant;

use nd_text::{JsonOptions, JsonWriter};

pub use facts::{
    AgentFacts, AgentView, AlertCounts, AlertFacts, DaemonFacts, HealthState, Link, MlFacts,
    MlMetrics, MlState, Sender, StreamFacts,
};
pub use request::DescribeRequest;

use self::request::Asked;
use crate::names::ContextsOptions;
use crate::{ApiError, Call, Caller, Operation, Reply};

/// Which sections an answer has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    Contexts,
    Search,
    Nodes,
    NodeInstances,
    Info,
    Versions,
    StreamPath,
    /// The nodes and, from [`Describe::answer`]'s caller, their functions.
    Functions,
}

impl What {
    fn has_nodes(self) -> bool {
        !matches!(self, Self::Info | Self::Versions)
    }

    fn has_node_info(self) -> bool {
        matches!(self, Self::Nodes | Self::StreamPath)
    }

    fn takes_contexts(self) -> bool {
        !matches!(self, Self::Info | Self::Versions | Self::Functions)
    }

    fn has_agents(self) -> bool {
        matches!(
            self,
            Self::Contexts | Self::Search | Self::NodeInstances | Self::Info | Self::Functions
        )
    }

    fn has_versions(self) -> bool {
        !matches!(self, Self::Nodes | Self::Info | Self::StreamPath)
    }

    fn default_options(self) -> ContextsOptions {
        use ContextsOptions as O;
        match self {
            Self::Contexts => O::PRIORITIES | O::RETENTION | O::LIVENESS | O::FAMILY | O::UNITS,
            Self::Search => {
                O::FAMILY | O::UNITS | O::TITLES | O::LABELS | O::INSTANCES | O::DIMENSIONS
            }
            _ => O::empty(),
        }
    }

    /// The names that `options=debug` shows for the sections.
    fn sections(self) -> &'static [&'static str] {
        match self {
            Self::Contexts => &["versions", "agents", "nodes", "contexts"],
            Self::Search => &["versions", "agents", "nodes", "search"],
            Self::Nodes => &["nodes", "nodes-info"],
            Self::NodeInstances => &[
                "versions",
                "agents",
                "agents-info",
                "nodes",
                "nodes-instances",
            ],
            Self::Info => &["agents", "agents-info"],
            Self::Versions => &["versions"],
            Self::StreamPath => &["nodes", "nodes-stream-path"],
            Self::Functions => &["versions", "agents", "nodes"],
        }
    }
}

/// How long the parts of an answer took.
struct Timings {
    received: Instant,
    walked: Instant,
}

impl Timings {
    fn ms(from: Instant, to: Instant) -> f64 {
        to.duration_since(from).as_micros() as f64 / 1000.0
    }
}

/// One of the endpoints that describe nodes and contexts.
pub struct Describe {
    pub what: What,
    pub view: Arc<AgentView>,
}

impl Operation for Describe {
    type Request = DescribeRequest;

    fn parse(&self, call: &Call<'_>) -> Result<DescribeRequest, ApiError> {
        Ok(DescribeRequest::parse(self.what, &call.params))
    }

    fn run(&self, caller: &Caller<'_>, request: &DescribeRequest) -> Result<Reply, ApiError> {
        self.answer(caller, request, &|_, _, _| {})
    }
}

/// Writes the member `functions` from the listed nodes; the flag says that the answer is for a model.
pub(super) type WriteFunctions<'a> = dyn Fn(&mut JsonWriter, &[Arc<nd_model::Host>], bool) + 'a;

impl Describe {
    /// The answer. Only [`What::Functions`] calls `functions`.
    pub(super) fn answer(
        &self,
        caller: &Caller<'_>,
        request: &DescribeRequest,
        functions: &WriteFunctions<'_>,
    ) -> Result<Reply, ApiError> {
        let received = Instant::now();
        let control = caller.control.with_timeout_ms(request.timeout);
        let asked = Asked::new(self.what, request, caller.now);
        // C's words for these endpoints
        let found = walk::walk(&self.view, &asked, &control).map_err(|e| match e {
            ApiError::Timeout => ApiError::new(504, "query timeout"),
            ApiError::Cancelled => ApiError::new(499, "query interrupted"),
            other => other,
        })?;
        let timings = Timings {
            received,
            walked: Instant::now(),
        };

        let minified = asked.has(ContextsOptions::MINIFY) && !asked.has(ContextsOptions::DEBUG);
        let mut json = JsonWriter::new(if minified {
            JsonOptions::MINIFY
        } else {
            JsonOptions::default()
        });
        if !asked.has(ContextsOptions::MCP) {
            json.member_add_uint64("api", 2);
        }
        if asked.has(ContextsOptions::DEBUG) {
            write_request(&mut json, &asked, request);
        }
        if self.what.has_nodes() {
            node::write(&mut json, &self.view, &asked, &found.nodes);
        }
        match self.what {
            What::Contexts => contexts::write(&mut json, &asked, &found.contexts),
            What::Search => search::write(&mut json, &asked, &found),
            What::Functions => functions(&mut json, &found.nodes, asked.has(ContextsOptions::MCP)),
            _ => {}
        }
        if self.what.has_versions() {
            found.versions.write(&mut json);
        }
        if self.what.has_agents() {
            agents::write(&mut json, &self.view, caller, &asked, &timings);
        }
        if !asked.has(ContextsOptions::MCP) {
            json.member_add_object("timings");
            json.member_add_double("routing_ms", 0.0);
            json.member_add_double("node_max_ms", 0.0);
            json.member_add_double("total_ms", Timings::ms(received, Instant::now()));
            json.object_close();
        }
        Ok(Reply::json(json.finalize()))
    }
}

const OPTION_NAMES: [&str; 17] = [
    "minify",
    "debug",
    "config",
    "instances",
    "values",
    "summary",
    "mcp",
    "dimensions",
    "labels",
    "priorities",
    "titles",
    "retention",
    "liveness",
    "family",
    "units",
    "rfc3339",
    "long-json-keys",
];

/// What the debug option shows: how the request was understood.
fn write_request(json: &mut JsonWriter, asked: &Asked, request: &DescribeRequest) {
    let with_contexts = matches!(asked.what, What::Contexts | What::Search);
    json.member_add_object("request");
    json.member_add_array("mode");
    for section in asked.what.sections() {
        json.add_array_item_string(section);
    }
    json.array_close();
    json.member_add_array("options");
    for (bit, name) in OPTION_NAMES.iter().enumerate() {
        if asked.options.bits() & (1 << bit) != 0 {
            json.add_array_item_string(name);
        }
    }
    json.array_close();

    json.member_add_object("scope");
    json.member_add_string_opt("scope_nodes", request.scope_nodes.as_deref());
    if with_contexts {
        json.member_add_string_opt("scope_contexts", request.scope_contexts.as_deref());
    }
    json.object_close();
    json.member_add_object("selectors");
    json.member_add_string_opt("nodes", request.nodes.as_deref());
    if with_contexts {
        json.member_add_string_opt("contexts", request.contexts.as_deref());
    }
    json.object_close();
    json.member_add_object("filters");
    if asked.what == What::Search {
        json.member_add_string_opt("q", request.q.as_deref());
    }
    let rfc3339 = asked.has(ContextsOptions::RFC3339);
    json.member_add_time_t_formatted("after", request.after, rfc3339);
    json.member_add_time_t_formatted("before", request.before, rfc3339);
    json.object_close();
    json.object_close();
}
