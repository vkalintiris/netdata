// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v3/alerts`: who asks goes through the nodes and their charts, and gives them here one after the other.

use nd_model::{Chart, Host, SlotId};
use nd_text::sanitize::label_name;
use netdata_health_engine::answers::list::{self as written, Alert, Node, Question, Statuses};
use netdata_health_engine::answers::{Place, Sink};
use netdata_health_engine::pattern::Pattern;

use crate::Health;
use crate::shown;

/// With the NUL that C has.
const LONGEST_LABEL_NAME: usize = 200;

/// The alerts that were found for a question.
pub struct List<'a> {
    health: &'a Health,
    found: written::List,
    /// For the alerts of `alerts.d`, which have to be in both. Which charts are in question is for the caller to say.
    contexts: [Pattern; 2],
}

impl Health {
    #[must_use]
    pub fn list(&self, question: Question, contexts: [Pattern; 2]) -> List<'_> {
        List {
            health: self,
            found: written::List::new(question),
            contexts,
        }
    }
}

impl List<'_> {
    /// Whether the node, which the next alerts are of, may have some of `health.d` that are wanted. It is said without a look
    /// at each of them, so there may be none.
    pub fn begin_node(&mut self, host: &Host, number: usize) -> bool {
        let name = if self.found.question().form.is_mcp {
            host.info().hostname.as_bytes().into()
        } else {
            Vec::new()
        };
        self.found.begin_node(Node { number, name });
        let Some(counts) = self.health.of_host(host).life.counts() else {
            return true;
        };
        let has = |count: u32| count > 0;
        self.found.question().statuses.accept_any(&Statuses {
            uninitialized: has(counts.uninitialized),
            undefined: has(counts.undefined),
            clear: has(counts.clear),
            raised: has(counts.warning) || has(counts.critical),
            warning: has(counts.warning),
            critical: has(counts.critical),
        })
    }

    /// Adds the alerts of `health.d` that a chart has. Returns whether one of them is wanted.
    pub fn add_chart(&mut self, chart: &Chart) -> bool {
        let Some(shown) = chart.slots.get::<shown::Chart>(SlotId::Health) else {
            return false;
        };
        let info = chart.info().clone();
        let labels = chart.labels();
        // the collector of the chart
        let module = labels
            .get("_collect_module")
            .map_or(&b""[..], |module| module.as_bytes());
        let mut is_any = false;
        for alert in shown.alerts() {
            let definition = &alert.config.rule.definition;
            let rule = &definition.rule;
            let number = i64::from(alert.number);
            if !self.found.wants(&rule.name, number) {
                continue;
            }
            let now = alert.now();
            let state = now.state;
            if !self.found.question().statuses.accept(state.status as i32) {
                continue;
            }
            is_any = true;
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
                context: info.context.as_bytes(),
                chart: &shown.id,
                chart_name: info.name.as_bytes(),
                family: info.family.as_bytes(),
                module,
                status: state.status as i32,
                value: Some(state.value),
                updated: state.updated,
                last_id: now.last.global_id,
                last_uuid: now.last.transition,
                changed: state.changed,
                changed_value: Some(state.changed_value),
            });
        }
        is_any
    }

    /// Adds the alerts of `alerts.d` that a node has. Returns whether one of them is wanted.
    pub fn add_others(&mut self, host: &Host) -> bool {
        let mut is_any = false;
        if let Some(others) = self.health.others() {
            others.alerts(host.machine_guid.as_bytes(), &mut |alert| {
                let mut contexts = self.contexts.iter();
                if contexts.all(|contexts| contexts.accepts(alert.context))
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
    pub fn write<'s>(mut self, place: Place, sink: &'s mut Sink<'s>) {
        if self.found.has_groups() {
            self.health.each_alert(|rule| {
                self.found
                    .add_available(&rule.kind, &rule.component, &rule.class, &rule.recipient);
            });
        }
        self.found
            .write(|text| label_name(text, LONGEST_LABEL_NAME), place, sink);
    }
}
