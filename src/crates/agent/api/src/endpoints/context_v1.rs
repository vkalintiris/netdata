// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v1/contexts`, `/api/v1/context` and `/api/v3/context`: the contexts of one node, down to their dimensions.
//! C: `api_v1_contexts.c`.

use std::sync::Arc;

use nd_contexts::{Context, Instance, Metric, OpenHost, Span};
use nd_model::{Chart, Host, Labels};
use nd_query::Timeframe;
use nd_text::JsonWriter;
use nd_text::pattern::{PatternMatch, PrefixMode, SimplePattern};

use super::describe::{AgentView, DaemonFacts};
use super::pretty;
use crate::names::{ContextOptions as O, context_options};
use crate::{ApiError, Call, Caller, Operation, Reply, Watch};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContextRequest {
    /// The context of `context`; unused by `contexts`.
    pub context: Option<String>,
    /// Both are needed for relative values to mean something.
    pub after: i64,
    pub before: i64,
    pub options: O,
    /// Patterns of the daemon.
    pub chart_label_key: Option<String>,
    pub chart_labels_filter: Option<String>,
    pub dimensions: Option<String>,
}

pub struct ContextV1 {
    pub view: Arc<AgentView>,
    pub daemon: Arc<dyn DaemonFacts>,
    /// `context`: the one that the request names. `contexts`: all.
    pub single: bool,
}

struct Filters {
    after: i64,
    before: i64,
    label_key: Option<SimplePattern>,
    labels: Option<SimplePattern>,
    dimensions: Option<SimplePattern>,
}

impl Filters {
    fn excludes(&self, span: Option<Span>) -> bool {
        let (first, last) = span.map_or((0, 0), |s| (s.first, s.last));
        (self.after != 0 && (last == 0 || self.after > last))
            || (self.before != 0 && (first == 0 || self.before < first))
    }

    /// Whether a parent without a child that passes is left out.
    fn select(&self) -> bool {
        self.label_key.is_some() || self.labels.is_some() || self.dimensions.is_some()
    }
}

/// What the children that were written add up to.
#[derive(Clone, Copy, Default)]
struct Combined {
    written: bool,
    first: i64,
    last: i64,
    collected: bool,
}

impl Combined {
    fn of(span: Option<Span>) -> Self {
        let span = span.unwrap_or(Span {
            first: 0,
            last: 0,
            collected: false,
        });
        Self {
            written: true,
            first: span.first,
            last: span.last,
            collected: span.collected,
        }
    }

    fn add(&mut self, child: Self) {
        if !self.written {
            *self = Self {
                written: true,
                ..child
            };
        } else {
            self.first = self.first.min(child.first);
            self.last = self.last.max(child.last);
            self.collected |= child.collected;
        }
    }
}

struct Writing<'a> {
    watch: Watch<'a>,
    options: O,
    filters: Filters,
    now: i64,
}

impl Writing<'_> {
    fn times(&self, json: &mut JsonWriter, of: Combined) {
        let rfc3339 = self.options.contains(O::RFC3339);
        let last = if of.collected { self.now } else { of.last };
        json.member_add_time_t_formatted("first_time_t", of.first, rfc3339);
        json.member_add_time_t_formatted("last_time_t", last, rfc3339);
        json.member_add_boolean("collected", of.collected);
    }

    /// Nothing is ever shown as deleted: what has no data is gone.
    fn state(&self, json: &mut JsonWriter, collected: bool, hidden: bool) {
        if self.options.contains(O::DELETED) {
            json.member_add_boolean("deleted", false);
        }
        if self.options.contains(O::FLAGS) {
            json.member_add_array("flags");
            json.add_array_item_string(if collected { "COLLECTED" } else { "ARCHIVED" });
            if hidden {
                json.add_array_item_string("HIDDEN");
            }
            json.array_close();
        }
    }

    fn walks_dimensions(&self) -> bool {
        self.options.contains(O::DIMENSIONS) || self.filters.dimensions.is_some()
    }

    fn walks_instances(&self) -> bool {
        self.options
            .intersects(O::LABELS | O::INSTANCES | O::DIMENSIONS)
            || self.filters.select()
    }

    /// The dimensions of an instance that pass the filters.
    fn metrics<'a>(
        &'a self,
        instance: &Instance<Chart>,
    ) -> impl Iterator<Item = (Arc<Metric<Chart>>, Combined)> + 'a {
        instance.metrics().filter_map(move |metric| {
            let span = metric.span();
            // those without data are gone
            if span.is_none() || self.filters.excludes(span) {
                return None;
            }
            let named = self
                .filters
                .dimensions
                .as_ref()
                .is_none_or(|p| p.matches(&*metric.id) || p.matches(&*metric.name));
            named.then(|| (metric, Combined::of(span)))
        })
    }

    fn write_dimensions(&self, json: &mut JsonWriter, instance: &Instance<Chart>) {
        json.member_add_object("dimensions");
        for (metric, own) in self.metrics(instance) {
            json.member_add_object(&*metric.id);
            if self.options.contains(O::UUIDS) {
                json.member_add_string("uuid", metric.uuid.to_string());
            }
            json.member_add_string("name", &*metric.name);
            self.times(json, own);
            self.state(json, own.collected, metric.is_hidden());
            json.object_close();
        }
        json.object_close();
    }

    /// `None` when the filters leave the instance out.
    fn instance(&self, instance: &Instance<Chart>) -> Option<(Option<Arc<Labels>>, Combined)> {
        if self.filters.excludes(instance.span()) {
            return None;
        }
        let filtered_by_labels = self.filters.label_key.is_some() || self.filters.labels.is_some();
        let labels = (filtered_by_labels || self.options.contains(O::LABELS))
            .then(|| instance.labels().unwrap_or_default());
        if let Some(labels) = &labels {
            let fails = |p: &Option<SimplePattern>, pairs: bool| {
                p.as_ref().is_some_and(|p| {
                    let found = if pairs {
                        labels.match_pairs(p, ':')
                    } else {
                        labels.match_names(p)
                    };
                    found != PatternMatch::Positive
                })
            };
            if fails(&self.filters.label_key, false) || fails(&self.filters.labels, true) {
                return None;
            }
        }
        let mut combined = Combined::of(instance.span());
        if self.walks_dimensions() {
            combined = Combined::default();
            self.metrics(instance)
                .for_each(|(_, own)| combined.add(own));
            if self.filters.select() && !combined.written {
                return None;
            }
            combined.written = true;
        }
        let labels = labels.filter(|l| self.options.contains(O::LABELS) && !l.is_empty());
        Some((labels, combined))
    }

    fn write_instance(
        &self,
        json: &mut JsonWriter,
        context: &Context<Chart>,
        instance: &Instance<Chart>,
        labels: Option<&Labels>,
        combined: Combined,
    ) {
        let info = instance.info();
        json.member_add_object(&*instance.id);
        if self.options.contains(O::UUIDS) {
            json.member_add_string("uuid", info.uuid.to_string());
        }
        json.member_add_string("name", &*info.name);
        json.member_add_string("context", &*context.id);
        json.member_add_string("title", &*info.title);
        json.member_add_string("units", &*info.units);
        json.member_add_string("family", &*info.family);
        json.member_add_string("chart_type", info.chart_type.name());
        json.member_add_uint64("priority", info.priority.into());
        json.member_add_time_t("update_every", info.update_every.into());
        self.times(json, combined);
        let collected = instance.span().is_some_and(|s| s.collected);
        self.state(json, collected, info.hidden);
        if let Some(labels) = labels {
            json.member_add_object("labels");
            labels.write_json(json);
            json.object_close();
        }
        if self.walks_dimensions() {
            self.write_dimensions(json, instance);
        }
        json.object_close();
    }

    /// Writes the members of a context, inside an object `key` if there is one. `false` when it is left out.
    fn context(
        &self,
        json: &mut JsonWriter,
        key: Option<&str>,
        open: Option<&OpenHost<Chart>>,
        context: &Arc<Context<Chart>>,
    ) -> bool {
        let summary = context.summary();
        if (summary.hidden && !self.options.contains(O::HIDDEN))
            || self.filters.excludes(summary.span)
        {
            return false;
        }
        let mut combined = Combined::of(summary.span);
        let mut instances = Vec::new();
        if let Some(open) = open {
            combined = Combined::default();
            for instance in open.instances(context) {
                if !self.watch.more(json.as_bytes().len()) {
                    break;
                }
                if let Some((labels, own)) = self.instance(&instance) {
                    combined.add(own);
                    instances.push((instance, labels, own));
                }
            }
            if self.filters.select() && instances.is_empty() {
                return false;
            }
        }
        if let Some(key) = key {
            json.member_add_object(key);
        }
        json.member_add_string("title", &*summary.title);
        json.member_add_string("units", &*summary.units);
        json.member_add_string("family", &*summary.family);
        json.member_add_string("chart_type", summary.chart_type.name());
        json.member_add_uint64("priority", summary.priority.into());
        self.times(json, combined);
        let collected = summary.span.is_some_and(|s| s.collected);
        self.state(json, collected, summary.hidden);
        if open.is_some() {
            json.member_add_object("charts");
            for (instance, labels, own) in &instances {
                if !self.watch.more(json.as_bytes().len()) {
                    break;
                }
                self.write_instance(json, context, instance, labels.as_deref(), *own);
            }
            json.object_close();
        }
        if key.is_some() {
            json.object_close();
        }
        true
    }
}

fn pattern(text: Option<&str>) -> Option<SimplePattern> {
    SimplePattern::from_config(text?, PrefixMode::Exact, true)
}

impl ContextV1 {
    fn host(&self, caller: &Caller<'_>) -> Result<Arc<Host>, ApiError> {
        self.view
            .hosts
            .by_guid(&caller.host.machine_guid)
            .ok_or_else(|| ApiError::not_found(""))
    }
}

impl Operation for ContextV1 {
    type Request = ContextRequest;

    fn parse(&self, call: &Call<'_>) -> Result<ContextRequest, ApiError> {
        let params = &call.params;
        let dimensions: Vec<&str> = params
            .all(&["dimension", "dim", "dimensions", "dims"])
            .collect();
        let request = ContextRequest {
            context: params.any(&["context", "ctx"]).map(str::to_owned),
            after: params.int("after").unwrap_or_default(),
            before: params.int("before").unwrap_or_default(),
            options: params.get("options").map_or_else(O::empty, context_options),
            chart_label_key: params.string("chart_label_key"),
            chart_labels_filter: params.string("chart_labels_filter"),
            dimensions: (!dimensions.is_empty()).then(|| dimensions.join("|")),
        };
        if self.single && request.context.is_none() {
            return Err(ApiError::bad_request("No context is given at the request."));
        }
        Ok(request)
    }

    fn run(&self, caller: &Caller<'_>, request: &ContextRequest) -> Result<Reply, ApiError> {
        let host = self.host(caller)?;
        let (mut after, mut before) = (request.after, request.before);
        if after != 0 && before != 0 {
            let frame = Timeframe::new(after, before, caller.now);
            (after, before) = (frame.after, frame.before);
        }
        let writing = Writing {
            watch: Watch::new(caller),
            options: request.options,
            filters: Filters {
                after,
                before,
                label_key: pattern(request.chart_label_key.as_deref()),
                labels: pattern(request.chart_labels_filter.as_deref()),
                dimensions: pattern(request.dimensions.as_deref()),
            },
            now: caller.now,
        };
        let of = self.view.contexts.host(&host.machine_guid);
        let open = of
            .as_ref()
            .filter(|_| writing.walks_instances())
            .map(|of| of.open());

        let mut json = pretty();
        if self.single {
            let id = request.context.as_deref().unwrap_or_default();
            let Some(context) = of.as_ref().and_then(|of| of.context(id)) else {
                return Ok(Reply::json("").code(404));
            };
            // a context that the request leaves out is an empty object
            let shown = writing.context(&mut json, None, open.as_ref(), &context);
            let code = if shown { 200 } else { 404 };
            return writing
                .watch
                .finish(Reply::json(json.finalize()).code(code));
        }

        json.member_add_string("hostname", &*host.info().hostname);
        json.member_add_string("machine_guid", &*host.machine_guid_text);
        let text = |id: Option<uuid::Uuid>| id.map(|id| id.to_string()).unwrap_or_default();
        json.member_add_string("node_id", text(host.node_id.load_full().map(|id| *id)));
        json.member_add_string("claim_id", text(self.daemon.claim_id(&host)));
        if writing.options.contains(O::LABELS) {
            json.member_add_object("host_labels");
            host.labels().write_json(&mut json);
            json.object_close();
        }
        json.member_add_object("contexts");
        if let Some(of) = &of {
            for context in of.contexts() {
                if !writing.watch.more(json.as_bytes().len()) {
                    break;
                }
                writing.context(&mut json, Some(&context.id), open.as_ref(), &context);
            }
        }
        json.object_close();
        writing.watch.finish(Reply::json(json.finalize()))
    }
}
