// SPDX-License-Identifier: GPL-3.0-or-later
//! `alerts`, `alert_transitions` and `alert_config` of v2 and v3: the alerts of all nodes. C: `api_v2_alert*.c`,
//! `api_v2_contexts.c`.

use std::sync::Arc;
use std::time::Instant;

use nd_health::{Health, HistoryQuestion, Which};
use nd_model::Host;
use nd_query::Timeframe;
use nd_text::number::{str2l, str2ul};
use nd_text::pattern::{PrefixMode, SimplePattern};
use nd_text::{JsonOptions, JsonWriter};
use netdata_health_engine::answers::history::{Cursor, Filter, Filters, Node};
use netdata_health_engine::answers::list::{Question, Statuses};
use netdata_health_engine::answers::{Form, Place};
use netdata_health_engine::cloud::read_id;
use netdata_health_engine::pattern::Pattern;
use uuid::Uuid;

use super::v1::written;
use super::walk::{Selection, walk};
use crate::endpoints::describe::{AgentView, OPTION_NAMES, write_nodes};
use crate::names::{AlertStatuses, ContextsOptions as O, contexts_options};
use crate::{ApiError, Call, Caller, Handler, Params, Reply, Watch};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Command {
    Alerts,
    Transitions,
    Config,
}

pub(super) struct V2 {
    pub command: Command,
    pub health: Arc<Health>,
    pub view: Arc<AgentView>,
}

/// The facets of the history: parameter, which is also the id, and name, in their order.
const FACETS: [(&str, &str); 9] = [
    ("f_status", "Alert Status"),
    ("f_type", "Alert Type"),
    ("f_role", "Recipient Role"),
    ("f_class", "Alert Class"),
    ("f_component", "Alert Component"),
    ("f_node", "Alert Node"),
    ("f_alert", "Alert Name"),
    ("f_instance", "Instance Name"),
    ("f_context", "Context"),
];

/// The order in which C echoes them, which is not the order above.
const ECHOED: [usize; 9] = [0, 3, 1, 4, 2, 5, 6, 7, 8];

const STATUS_NAMES: [&str; 6] = [
    "uninitialized",
    "undefined",
    "clear",
    "raised",
    "warning",
    "critical",
];

/// A request as it was asked: texts are patterns of the daemon.
#[derive(Default)]
pub(super) struct Asked {
    pub(super) scope_nodes: Option<String>,
    pub(super) nodes: Option<String>,
    pub(super) scope_contexts: Option<String>,
    pub(super) contexts: Option<String>,
    pub(super) options: O,
    pub(super) after: i64,
    pub(super) before: i64,
    /// Milliseconds; 0 is no limit.
    pub(super) timeout: u64,
    /// The most rows of a table for a model; 0 is no limit.
    pub(super) limit: usize,
    pub(super) alert: Option<String>,
    pub(super) transition: Option<String>,
    pub(super) status: AlertStatuses,
    pub(super) last: u32,
    pub(super) anchor: u64,
    pub(super) facets: [Option<String>; 9],
    /// Where a page of the history begins: the `nextCursor` of the page before.
    pub(super) cursor: Option<String>,
    pub(super) has_no_nodes: bool,
}

impl Asked {
    fn parse(params: &Params, command: Command) -> Self {
        let mut asked = Self::default();
        let is_history = command == Command::Transitions;
        for (name, value) in params.iter() {
            let text = || Some(value.to_string());
            match name {
                "scope_nodes" => asked.scope_nodes = text(),
                "nodes" => asked.nodes = text(),
                "scope_contexts" => asked.scope_contexts = text(),
                "contexts" => asked.contexts = text(),
                "context" if is_history => asked.contexts = text(),
                "options" => asked.options |= contexts_options(value),
                "after" => asked.after = str2l(value.as_bytes()),
                "before" => asked.before = str2l(value.as_bytes()),
                "timeout" => asked.timeout = u64::try_from(str2l(value.as_bytes())).unwrap_or(0),
                "cardinality" | "cardinality_limit" => {
                    let limit = str2ul(value.as_bytes());
                    asked.limit = usize::try_from(limit).unwrap_or(usize::MAX);
                }
                "alert" => asked.alert = text(),
                "transition" => asked.transition = text(),
                "status" if !is_history => asked.status = AlertStatuses::parse(value),
                "last" if is_history => asked.last = str2ul(value.as_bytes()) as u32,
                "anchor_gi" if is_history => asked.anchor = str2ul(value.as_bytes()),
                _ if is_history => {
                    let facet = FACETS.iter().position(|(param, _)| *param == name);
                    if let Some(of) = facet.and_then(|i| asked.facets.get_mut(i)) {
                        *of = text();
                    }
                }
                _ => {}
            }
        }
        if is_history {
            asked.options.remove(O::INSTANCES);
            asked.last = asked.last.max(1);
        } else {
            asked.options.remove(O::CONFIGURATIONS);
            // who asks for the alert of a transition wants to see that alert
            if asked.transition.is_some() {
                asked.options |= O::INSTANCES;
            }
        }
        asked
    }

    fn has(&self, option: O) -> bool {
        self.options.contains(option)
    }

    fn is_minified(&self) -> bool {
        self.has(O::MINIFY) && !self.has(O::DEBUG)
    }

    /// The two lists of contexts, both of which an alert has to be in.
    fn context_patterns(&self) -> [Pattern; 2] {
        [&self.scope_contexts, &self.contexts].map(|text| pattern(text.as_deref()))
    }

    /// Without a window both times are 0.
    fn times(&self, now: i64) -> Option<Timeframe> {
        (self.after != 0 || self.before != 0).then(|| Timeframe::new(self.after, self.before, now))
    }
}

fn pattern(text: Option<&str>) -> Pattern {
    Pattern::of_request(text.unwrap_or_default().as_bytes())
}

fn nodes_pattern(text: Option<&str>) -> Option<SimplePattern> {
    SimplePattern::from_config(text?, PrefixMode::Exact, true)
}

impl Handler for V2 {
    fn handle(&self, call: &Call<'_>) -> Result<Reply, ApiError> {
        let asked = Asked::parse(&call.params, self.command);
        // counted from the arrival of the request
        let caller = call.with_timeout_ms(asked.timeout);
        match self.command {
            Command::Alerts => self.alerts(&caller, &asked),
            Command::Transitions => self.transitions(&caller, &asked),
            Command::Config => self.config(&call.caller, &call.params),
        }
    }
}

/// Why a walk or a long read ended early, in the words of C.
fn ended(error: ApiError) -> ApiError {
    match error {
        ApiError::Timeout => ApiError::new(504, "query timeout"),
        ApiError::Cancelled => ApiError::new(499, "query interrupted"),
        other => other,
    }
}

/// The document up to the members that the endpoint is about.
fn begin(command: Command, asked: &Asked) -> JsonWriter {
    let mut json = JsonWriter::new(if asked.is_minified() {
        JsonOptions::MINIFY
    } else {
        JsonOptions::default()
    });
    if !asked.has(O::MCP) {
        json.member_add_uint64("api", 2);
    }
    if asked.has(O::DEBUG) {
        write_request(&mut json, command, asked);
    }
    json
}

/// Adds the members that health writes, and ends the document.
fn end(mut json: JsonWriter, members: &[u8], asked: &Asked, received: Instant) -> Reply {
    json.raw(members);
    if !asked.has(O::MCP) {
        json.member_add_object("timings");
        json.member_add_double("routing_ms", 0.0);
        json.member_add_double("node_max_ms", 0.0);
        let total = received.elapsed().as_micros() as f64 / 1000.0;
        json.member_add_double("total_ms", total);
        json.object_close();
    }
    Reply::json(json.finalize())
}

impl V2 {
    pub(super) fn alerts(&self, caller: &Caller<'_>, asked: &Asked) -> Result<Reply, ApiError> {
        let received = Instant::now();
        let control = caller.control.with_timeout_ms(asked.timeout);
        let frame = asked.times(caller.now);
        let mut selection = Selection {
            scope_nodes: nodes_pattern(asked.scope_nodes.as_deref()),
            nodes: nodes_pattern(asked.nodes.as_deref()),
            scope_contexts: nodes_pattern(asked.scope_contexts.as_deref()),
            scope_contexts_text: asked.scope_contexts.clone(),
            contexts: nodes_pattern(asked.contexts.as_deref()),
            window: frame.map(|frame| nd_contexts::Window {
                after: frame.after,
                before: frame.before,
            }),
            now: frame.map_or(caller.now, |frame| frame.now),
        };
        let mut contexts = asked.context_patterns();
        let wanted = |status: AlertStatuses| asked.status.contains(status);
        let mut question = Question {
            names: pattern(asked.alert.as_deref()),
            statuses: Statuses {
                uninitialized: wanted(AlertStatuses::UNINITIALIZED),
                undefined: wanted(AlertStatuses::UNDEFINED),
                clear: wanted(AlertStatuses::CLEAR),
                raised: wanted(AlertStatuses::RAISED),
                warning: wanted(AlertStatuses::WARNING),
                critical: wanted(AlertStatuses::CRITICAL),
            },
            number: 0,
            form: Form {
                is_mcp: asked.has(O::MCP),
                is_rfc3339: asked.has(O::RFC3339),
                has_long_names: asked.has(O::LONG_JSON_KEYS),
                ..Form::default()
            },
            has_names: asked.has(O::SUMMARY),
            has_alerts: asked.has(O::INSTANCES),
            has_values: asked.has(O::VALUES),
            has_lines: !asked.is_minified(),
            most: asked.limit,
        };

        // with a transition only its alert is looked at
        if let Some(transition) = &asked.transition {
            let of = read_id(transition.as_bytes())
                .and_then(|id| self.health.alert_of_transition(id))
                .ok_or_else(|| ApiError::not_found(""))?;
            let node = Uuid::from_bytes(of.node).to_string();
            selection.scope_nodes = nodes_pattern(Some(&node));
            selection.nodes = None;
            question.number = of.number;
            if !of.context.is_empty() {
                let context = String::from_utf8_lossy(&of.context);
                selection.scope_contexts = nodes_pattern(Some(&context));
                selection.scope_contexts_text = Some(context.to_string());
                selection.contexts = None;
                contexts = [Pattern::of_request(&of.context), Pattern::default()];
            }
        }

        let has_members = question.has_names || question.has_alerts || question.has_values;
        let has_lines = question.has_lines;
        let mut list = self.health.list(question, contexts);
        let nodes = walk(&self.view, &selection, Some(&mut list), &control).map_err(ended)?;

        let mut json = begin(self.command, asked);
        if !asked.has_no_nodes {
            write_nodes(&mut json, &self.view, asked.options, &nodes);
        }
        let watch = Watch::new(caller);
        let members = written(&watch, Vec::new(), |sink| {
            if has_members {
                let place = Place {
                    depth: 1,
                    // without the nodes nothing may be before them
                    has_members: !asked.has_no_nodes || asked.has(O::DEBUG),
                    has_lines,
                };
                list.write(place, sink);
            }
        });
        watch.finish(end(json, &members, asked, received))
    }

    pub(super) fn transitions(
        &self,
        caller: &Caller<'_>,
        asked: &Asked,
    ) -> Result<Reply, ApiError> {
        let received = Instant::now();
        let control = caller.control.with_timeout_ms(asked.timeout);
        let selection = Selection {
            scope_nodes: nodes_pattern(asked.scope_nodes.as_deref()),
            nodes: nodes_pattern(asked.nodes.as_deref()),
            scope_contexts: nodes_pattern(asked.scope_contexts.as_deref()),
            scope_contexts_text: asked.scope_contexts.clone(),
            contexts: nodes_pattern(asked.contexts.as_deref()),
            window: None,
            now: caller.now,
        };
        let nodes = walk(&self.view, &selection, None, &control).map_err(ended)?;

        let which = match &asked.transition {
            Some(transition) => {
                let id = read_id(transition.as_bytes());
                if id.is_none() {
                    tracing::error!("HEALTH: Invalid transition given {transition}");
                }
                id.map(Which::One)
            }
            None => {
                let (after, before) = asked
                    .times(caller.now)
                    .map_or((0, 0), |frame| (frame.after, frame.before));
                Some(Which::Of {
                    nodes: nodes
                        .iter()
                        .map(|host| *host.machine_guid.as_bytes())
                        .collect(),
                    after,
                    before,
                })
            }
        };
        let [
            status,
            kind,
            recipient,
            class,
            component,
            node,
            alert,
            chart,
            context,
        ] = std::array::from_fn(|i| {
            let (id, name) = FACETS.get(i).copied().unwrap_or_default();
            Filter {
                id: id.as_bytes(),
                name: name.as_bytes(),
                order: i as u32 + 1,
                pattern: asked
                    .facets
                    .get(i)
                    .and_then(Option::as_deref)
                    .unwrap_or_default()
                    .as_bytes(),
            }
        });
        let cursor = match asked.cursor.as_deref() {
            Some(text) => Some(
                Cursor::read(text.as_bytes())
                    .ok_or_else(|| ApiError::new(400, "Invalid cursor value"))?,
            ),
            None => None,
        };
        let question = HistoryQuestion {
            which,
            contexts: asked.context_patterns(),
            alerts: pattern(asked.alert.as_deref()),
            filters: Filters {
                status,
                class,
                kind,
                component,
                recipient,
                node,
                alert,
                chart,
                context,
            },
            anchor: asked.anchor,
            cursor,
            most: asked.last,
            form: Form {
                is_mcp: asked.has(O::MCP),
                is_rfc3339: asked.has(O::RFC3339),
                has_long_names: asked.has(O::LONG_JSON_KEYS),
                has_definitions: asked.has(O::CONFIGURATIONS),
                is_debug: asked.has(O::DEBUG),
            },
        };

        let json = begin(self.command, asked);
        let place = Place {
            depth: 1,
            has_members: !asked.has(O::MCP) || asked.has(O::DEBUG),
            has_lines: !asked.is_minified(),
        };
        let mut is_done = true;
        let watch = Watch::new(caller);
        let members = written(&watch, Vec::new(), |sink| {
            let is_over = || control.check().is_err();
            is_done =
                self.health
                    .history(question, is_over, |guid| self.node_of(guid), place, sink);
        });
        if !is_done {
            return Err(ended(control.check().err().unwrap_or(ApiError::Timeout)));
        }
        watch.finish(end(json, &members, asked, received))
    }

    /// What the history says of the node with this GUID.
    fn node_of(&self, guid: &[u8]) -> Option<Node> {
        let host: Arc<Host> = self
            .view
            .hosts
            .by_guid(&Uuid::try_parse_ascii(guid).ok()?)?;
        let cloud_id = host.node_id.load_full();
        Some(Node {
            name: host.info().hostname.as_bytes().to_vec(),
            cloud_id: cloud_id.map_or([0; 16], |id| *id.as_bytes()),
        })
    }

    fn config(&self, caller: &Caller<'_>, params: &Params) -> Result<Reply, ApiError> {
        let Some(config) = params.get("config") else {
            return Err(ApiError::bad_request(
                "A config hash ID is required. Add ?config=UUID query param",
            ));
        };
        if config.len() != 36 || Uuid::try_parse(config).is_err() {
            return Err(ApiError::bad_request(
                "Invalid config hash ID. The config query param must be a UUID",
            ));
        }
        let mut found = Ok(false);
        let watch = Watch::new(caller);
        let mut body = written(&watch, b"{".to_vec(), |sink| {
            let place = Place {
                depth: 1,
                has_members: false,
                has_lines: true,
            };
            found = self.health.alert_config(config.as_bytes(), place, sink);
        });
        body.extend_from_slice(b"\n}\n");
        match found {
            Ok(true) => watch.finish(Reply::json(body)),
            Ok(false) => Err(ApiError::not_found("Config is not found.")),
            Err(_) => Err(ApiError::new(500, "Failed to execute SQL query.")),
        }
    }
}

/// What the debug option shows: how the request was understood.
fn write_request(json: &mut JsonWriter, command: Command, asked: &Asked) {
    let is_history = command == Command::Transitions;
    let rfc3339 = asked.has(O::RFC3339);
    json.member_add_object("request");
    json.member_add_array("mode");
    json.add_array_item_string("nodes");
    let mode = if is_history {
        "alert_transitions"
    } else {
        "alerts"
    };
    json.add_array_item_string(mode);
    json.array_close();
    json.member_add_array("options");
    for (bit, name) in OPTION_NAMES.iter().enumerate() {
        if asked.options.bits() & (1 << bit) != 0 {
            json.add_array_item_string(name);
        }
    }
    json.array_close();

    json.member_add_object("scope");
    json.member_add_string_opt("scope_nodes", asked.scope_nodes.as_deref());
    if !is_history {
        json.member_add_string_opt("scope_contexts", asked.scope_contexts.as_deref());
    }
    json.object_close();

    json.member_add_object("selectors");
    json.member_add_string_opt("nodes", asked.nodes.as_deref());
    if !is_history {
        json.member_add_string_opt("contexts", asked.contexts.as_deref());
    }
    json.member_add_object("alerts");
    if is_history {
        json.member_add_string_opt("context", asked.contexts.as_deref());
        json.member_add_uint64("anchor_gi", asked.anchor);
        json.member_add_uint64("last", asked.last.into());
    } else {
        json.member_add_array("status");
        for (bit, name) in STATUS_NAMES.iter().enumerate() {
            if asked.status.bits() & (1 << bit) != 0 {
                json.add_array_item_string(name);
            }
        }
        json.array_close();
    }
    json.member_add_string_opt("alert", asked.alert.as_deref());
    json.member_add_string_opt("transition", asked.transition.as_deref());
    json.object_close();
    json.object_close();

    json.member_add_object("filters");
    json.member_add_time_t_formatted("after", asked.after, rfc3339);
    json.member_add_time_t_formatted("before", asked.before, rfc3339);
    json.object_close();

    if is_history {
        json.member_add_object("facets");
        for i in ECHOED {
            if let (Some((param, _)), Some(value)) = (FACETS.get(i), asked.facets.get(i)) {
                json.member_add_string_opt(param, value.as_deref());
            }
        }
        json.object_close();
    }
    json.object_close();
}
