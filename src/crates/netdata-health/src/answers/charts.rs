// SPDX-License-Identifier: GPL-3.0-or-later
//! The alerts for the answers about charts and nodes: C writes those, and asks here for what they say of alerts.

use std::sync::Arc;

use netdata_agent::{ChartRef, Text};
use netdata_health_engine::answers::charts::{self as written, Alert, Variable, Variables};
use netdata_health_engine::answers::{Place, Sink};
use netdata_health_engine::engine::Status;

use crate::entry::Host;
use crate::interface as c;
use crate::others;
use crate::shown::{Alerts, Chart, Picture};

fn alert_of(alert: &Picture) -> Alert<'_> {
    let rule = &alert.config.rule.definition.rule;
    let state = alert.state();
    Alert {
        name: &rule.name,
        units: alert.units(),
        every: rule.every,
        status: state.status,
        value: state.value,
    }
}

/// Alerts for C.
pub(crate) struct List {
    /// They point into what follows.
    alerts: Vec<c::Alert>,
    _pictures: Vec<Arc<Picture>>,
    _charts: Vec<Text>,
}

impl List {
    pub(crate) fn of_chart(chart: &Chart) -> Self {
        let pictures = chart.alerts();
        Self {
            alerts: pictures.iter().map(|one| for_c(one, b"")).collect(),
            _pictures: pictures,
            _charts: Vec::new(),
        }
    }

    /// Without the alerts whose charts are gone.
    pub(crate) fn of_host(alerts: &Alerts) -> Self {
        let pictures = alerts.list();
        let mut alerts = Vec::with_capacity(pictures.len());
        let mut charts = Vec::new();
        // those of a chart were made together
        for of_chart in pictures.chunk_by(|a, b| Arc::ptr_eq(&a.chart, &b.chart)) {
            let shown = &of_chart[0].chart;
            let Some(texts) = shown.hold().map(|held| held.chart().texts()) else {
                continue;
            };
            let name = match texts.name.as_bytes() {
                b"" => texts.id,
                _ => texts.name,
            };
            charts.push(name);
            let name = charts.last().map_or(&[][..], Text::as_bytes);
            alerts.extend(of_chart.iter().map(|alert| for_c(alert, name)));
        }
        Self {
            alerts,
            _pictures: pictures,
            _charts: charts,
        }
    }

    pub(crate) fn alerts(&self) -> &[c::Alert] {
        &self.alerts
    }
}

/// Valid as long as both.
fn for_c(alert: &Picture, chart: &[u8]) -> c::Alert {
    let alert = alert_of(alert);
    c::Alert {
        name: c::Bytes::of(alert.name),
        chart: c::Bytes::of(chart),
        units: c::Bytes::of(alert.units),
        every: alert.every,
        status: alert.status,
        status_name: c::Bytes::of(Status::name_of(alert.status).as_bytes()),
        value: alert.value,
    }
}

pub(crate) fn counts(of: &Host) -> c::NodeCounts {
    let others = others::sums(&of.log.node);
    let mut counts = c::NodeCounts {
        of_alerts_d: c::Counts {
            clear: others.clear,
            warning: others.warning,
            critical: others.critical,
            ..c::Counts::default()
        },
        has_changed_charts: of.life.is_changed(),
        ..c::NodeCounts::default()
    };
    for alert in of.alerts.list() {
        counts.all += 1;
        counts.of_health_d.add(alert.state().status);
    }
    counts
}

impl c::Counts {
    fn add(&mut self, status: i32) {
        const UNDEFINED: i32 = Status::Undefined as i32;
        const UNINITIALIZED: i32 = Status::Uninitialized as i32;
        const CLEAR: i32 = Status::Clear as i32;
        const WARNING: i32 = Status::Warning as i32;
        const CRITICAL: i32 = Status::Critical as i32;

        *match status {
            UNDEFINED => &mut self.undefined,
            UNINITIALIZED => &mut self.uninitialized,
            CLEAR => &mut self.clear,
            WARNING => &mut self.warning,
            CRITICAL => &mut self.critical,
            _ => return,
        } += 1;
    }
}

/// Of both kinds of alerts together.
pub(crate) fn versions(of: &Host) -> c::Versions {
    let own = of.alerts.versions();
    let others = others::sums(&of.log.node);
    c::Versions {
        alerts: own.alerts.wrapping_add(others.alerts.into()),
        events: own.events.wrapping_add(others.transitions.into()),
    }
}

/// `chart` is `None` for one that never had alerts.
pub(crate) fn alarms<'a>(chart: Option<&Chart>, place: Place, sink: &'a mut Sink<'a>) {
    let alerts = chart.map(Chart::alerts).unwrap_or_default();
    written::alarms(alerts.iter().map(|alert| alert_of(alert)), place, sink);
}

/// Nothing if the chart has no alert.
pub(crate) fn details<'a>(
    chart: &Chart,
    has_long_names: bool,
    place: Place,
    sink: &'a mut Sink<'a>,
) {
    let alerts = chart.alerts();
    if !alerts.is_empty() {
        let alerts = alerts.iter().map(|alert| alert_of(alert));
        written::details(alerts, has_long_names, place, sink);
    }
}

/// The alerts of a node as variables of `chart`, which is one of its charts.
pub(crate) fn variables<'a>(
    alerts: Option<&Alerts>,
    chart: ChartRef<'_>,
    place: Place,
    sink: &'a mut Sink<'a>,
) {
    let alerts = alerts.map(Alerts::list).unwrap_or_default();
    let mut variables = Variables::default();
    for alert in &alerts {
        let Some(of) = alert.chart.hold() else {
            continue;
        };
        let variable = Variable {
            value: alert.state().value,
            chart: alert.chart.id.clone(),
            context: of.chart().texts().context.as_bytes().into(),
            score: of.chart().common_labels(chart),
        };
        drop(of);
        variables.add(&alert.config.rule.definition.rule.name, variable);
    }
    variables.write(place, sink);
}
