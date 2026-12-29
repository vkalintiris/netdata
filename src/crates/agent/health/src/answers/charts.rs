// SPDX-License-Identifier: GPL-3.0-or-later
//! The alerts of charts and nodes, for the answers about those.

use std::sync::Arc;

use nd_model::{Chart, Host, SlotId};
use netdata_health_engine::answers::charts::{self as written, Alert, Variable, Variables};
use netdata_health_engine::answers::{Place, Sink};
use netdata_health_engine::engine::Status;

use crate::Health;
use crate::others::Sums;
use crate::shown::{self, ChartCounts, Counts, Picture, Versions};

fn alert_of(alert: &Picture) -> Alert<'_> {
    let rule = &alert.config.rule.definition.rule;
    let state = alert.state();
    Alert {
        name: &rule.name,
        units: alert.units(),
        every: rule.every,
        status: state.status as i32,
        value: state.value,
    }
}

/// An alert in short.
#[derive(Clone, Debug, PartialEq)]
pub struct ShownAlert {
    pub name: String,
    /// The id of its chart.
    pub chart: String,
    /// The name of its chart, or the id of one without a name.
    pub chart_name: String,
    pub units: String,
    /// Seconds between two evaluations.
    pub every: i32,
    pub status: Status,
    /// NaN if there is none.
    pub value: f64,
}

impl ShownAlert {
    fn of(alert: &Picture, chart: &Chart) -> Self {
        let text = |text: &[u8]| String::from_utf8_lossy(text).into_owned();
        let rule = &alert.config.rule.definition.rule;
        let state = alert.state();
        let name = &chart.info().name;
        Self {
            name: text(&rule.name),
            chart: chart.id.to_string(),
            chart_name: if name.is_empty() {
                chart.id.to_string()
            } else {
                name.to_string()
            },
            units: text(alert.units()),
            every: rule.every,
            status: state.status,
            value: state.value,
        }
    }
}

/// How many alerts a node has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NodeCounts {
    pub of_health_d: Counts,
    pub of_alerts_d: Sums,
    /// Charts wait for their alerts.
    pub has_changed_charts: bool,
}

/// `None` for a chart that never had alerts.
fn shown_of(chart: &Chart) -> Option<Arc<shown::Chart>> {
    chart.slots.get(SlotId::Health)
}

fn alerts_of(chart: &Chart) -> Vec<Arc<Picture>> {
    shown_of(chart).map_or_else(Vec::new, |shown| shown.alerts())
}

impl Health {
    /// The alerts of `health.d` that a chart has, in the order in which they were made.
    #[must_use]
    pub fn alerts_of_chart(&self, chart: &Chart) -> Vec<ShownAlert> {
        let alerts = alerts_of(chart);
        alerts
            .iter()
            .map(|alert| ShownAlert::of(alert, chart))
            .collect()
    }

    /// Those of a whole node, without the alerts whose charts are gone.
    #[must_use]
    pub fn alerts_of_host(&self, host: &Host) -> Vec<ShownAlert> {
        let alerts = self.of_host(host).alerts.list();
        let shown = |alert: &Arc<Picture>| {
            let chart = alert.chart.chart.upgrade()?;
            Some(ShownAlert::of(alert, &chart))
        };
        alerts.iter().filter_map(shown).collect()
    }

    /// Without a look at each alert.
    #[must_use]
    pub fn counts_of_chart(&self, chart: &Chart) -> ChartCounts {
        shown_of(chart).map_or_else(ChartCounts::default, |shown| shown.counts())
    }

    #[must_use]
    pub fn counts_of_host(&self, host: &Host) -> NodeCounts {
        let of = self.of_host(host);
        let mut counts = NodeCounts {
            of_alerts_d: self.sums_of_others(&of.log.node),
            has_changed_charts: of.life.is_changed(),
            ..NodeCounts::default()
        };
        for alert in of.alerts.list() {
            counts.of_health_d.add(alert.state().status);
        }
        counts
    }

    /// Of both kinds of alerts together.
    #[must_use]
    pub fn versions(&self, host: &Host) -> Versions {
        let of = self.of_host(host);
        let own = of.alerts.versions();
        let others = self.sums_of_others(&of.log.node);
        Versions {
            alerts: own.alerts.wrapping_add(others.alerts.into()),
            events: own.events.wrapping_add(others.transitions.into()),
        }
    }

    /// The alerts of a chart, in the form of `/api/v1/charts`.
    pub fn write_chart_alarms<'a>(&self, chart: &Chart, place: Place, sink: &'a mut Sink<'a>) {
        let alerts = alerts_of(chart);
        written::alarms(alerts.iter().map(|alert| alert_of(alert)), place, sink);
    }

    /// The same for `/api/v3/contexts` and its like. Nothing if the chart has no alert.
    pub fn write_chart_details<'a>(
        &self,
        chart: &Chart,
        has_long_names: bool,
        place: Place,
        sink: &'a mut Sink<'a>,
    ) {
        let alerts = alerts_of(chart);
        if !alerts.is_empty() {
            let alerts = alerts.iter().map(|alert| alert_of(alert));
            written::details(alerts, has_long_names, place, sink);
        }
    }

    /// `/api/v1/alarm_variables`: the alerts of its node as variables of a chart.
    pub fn write_variables<'a>(&self, chart: &Chart, place: Place, sink: &'a mut Sink<'a>) {
        let host = chart.host.upgrade();
        let alerts = host.map_or_else(Vec::new, |host| self.of_host(&host).alerts.list());
        let labels = chart.labels();
        let mut variables = Variables::default();
        for alert in &alerts {
            let Some(of) = alert.chart.chart.upgrade() else {
                continue;
            };
            let variable = Variable {
                value: alert.state().value,
                chart: alert.chart.id.clone(),
                context: of.info().context.as_bytes().into(),
                score: of.labels().common_count(&labels),
            };
            variables.add(&alert.config.rule.definition.rule.name, variable);
        }
        variables.write(place, sink);
    }

    /// Why an alert of a chart has its state: its expressions with the values in them. It waits for the evaluation of the host.
    pub fn write_explained<'a>(
        &self,
        chart: &Arc<Chart>,
        alert: &[u8],
        place: Place,
        sink: &'a mut Sink<'a>,
    ) {
        let explained = chart
            .host
            .upgrade()
            .and_then(|host| self.with_node(&host, |node| node.explain(chart, alert)));
        written::explained(explained.as_ref(), place, sink);
    }

    /// The bytes of the logs of all hosts, and those of their alerts as readers see them, for the charts of the daemon.
    #[must_use]
    pub fn memory(&self) -> (usize, usize) {
        let mut alerts = 0;
        self.each_node(|node| alerts += node.of.alerts.len());
        let log = netdata_health_engine::log::memory();
        (log, alerts * std::mem::size_of::<Picture>())
    }
}
