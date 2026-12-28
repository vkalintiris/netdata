// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v3/alerts`: C goes through the nodes and their charts, and gives them here one after the other.

use netdata_agent::ChartRef;
use netdata_health_engine::answers::list::{self as written, Alert, Node};
use netdata_health_engine::answers::{Place, Sink};
use netdata_health_engine::pattern::Pattern;

use crate::configuration;
use crate::entry::Host;
use crate::interface as c;
use crate::node::copy_text;
use crate::others;
use crate::shown::Chart;

pub(crate) struct List {
    found: written::List,
    /// For the alerts of `alerts.d`, which have to be in both. Which charts are in question is for C to say.
    contexts: [Pattern; 2],
}

impl List {
    pub(crate) fn new(question: written::Question, contexts: [Pattern; 2]) -> Self {
        Self {
            found: written::List::new(question),
            contexts,
        }
    }

    /// Whether the node, which the next alerts are of, may have some of `health.d` that are wanted. It is said without a look
    /// at each of them, so there may be none. `of` is `None` for a host that never had any.
    pub(crate) fn begin_node(
        &mut self,
        host: &netdata_agent::Host,
        of: Option<&Host>,
        number: usize,
    ) -> bool {
        let name = if self.found.question().form.is_mcp {
            host.name().as_bytes().into()
        } else {
            Vec::new()
        };
        self.found.begin_node(Node { number, name });
        let Some(counts) = of.and_then(|host| host.life.counts()) else {
            return true;
        };
        let has = |count: u32| count > 0;
        self.found
            .question()
            .statuses
            .accept_any(&written::Statuses {
                uninitialized: has(counts.uninitialized),
                undefined: has(counts.undefined),
                clear: has(counts.clear),
                raised: has(counts.warning) || has(counts.critical),
                warning: has(counts.warning),
                critical: has(counts.critical),
            })
    }

    /// Adds the alerts of `health.d` that a chart has. Returns whether one of them is wanted.
    pub(crate) fn add_chart(&mut self, chart: ChartRef<'_>, shown: &Chart) -> bool {
        let mut about = None;
        for alert in shown.alerts() {
            let definition = &alert.config.rule.definition;
            let rule = &definition.rule;
            let number = i64::from(alert.number);
            if !self.found.wants(&rule.name, number) {
                continue;
            }
            let now = alert.now();
            let state = now.state;
            if !self.found.question().statuses.accept(state.status) {
                continue;
            }
            let (texts, module) = about.get_or_insert_with(|| (chart.texts(), module_of(chart)));
            self.found.add(&Alert {
                number,
                name: &rule.name,
                common_summary: &rule.summary,
                summary: alert.summary(&now),
                info: alert.info(&now),
                units: alert.units(),
                class: &definition.class,
                component: &definition.component,
                kind: &definition.kind,
                recipient: &definition.recipient,
                source: &alert.config.rule.place,
                definition: alert.config.rule.hash,
                context: texts.context.as_bytes(),
                chart: &shown.id,
                chart_name: texts.name.as_bytes(),
                family: texts.family.as_bytes(),
                module,
                status: state.status,
                value: Some(state.value),
                updated: state.updated,
                last_id: now.last.global_id,
                last_uuid: now.last.transition,
                changed: state.changed,
                changed_value: Some(state.changed_value),
            });
        }
        about.is_some()
    }

    /// Adds the alerts of `alerts.d` that a node has. Returns whether one of them is wanted.
    pub(crate) fn add_others(&mut self, node: &[u8; 16]) -> bool {
        let mut is_any = false;
        if let Some(others) = others::get() {
            others.alerts(node, &mut |alert| {
                if self
                    .contexts
                    .iter()
                    .all(|contexts| contexts.accepts(alert.context))
                    && self.found.wants(alert.name, alert.number)
                    && self.found.question().statuses.accept(alert.status)
                {
                    self.found.add(alert);
                    is_any = true;
                }
            });
        }
        is_any
    }

    /// Writes the members of the answer.
    pub(crate) fn write<'a>(mut self, place: Place, sink: &'a mut Sink<'a>) {
        if self.found.has_groups() {
            configuration::each(|rule| {
                self.found
                    .add_available(&rule.kind, &rule.component, &rule.class, &rule.recipient);
            });
        }
        self.found.write(clean_label, place, sink);
    }
}

/// The collector of a chart, as its label says it. Empty if it has none.
fn module_of(chart: ChartRef<'_>) -> Vec<u8> {
    let labels = chart.labels();
    let mut names = labels.iter();
    let module = names.find(|label| label.name.as_bytes() == b"_collect_module");
    module.map_or_else(Vec::new, |label| label.value.as_bytes().into())
}

fn clean_label(text: &[u8]) -> Vec<u8> {
    let mut label: Vec<u8> = Vec::new();
    // SAFETY: the text is valid for the call, and the visitor gets what it expects.
    unsafe { c::nd_health_clean_label(c::Bytes::of(text), copy_text, (&raw mut label).cast()) };
    label
}
