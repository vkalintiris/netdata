// SPDX-License-Identifier: GPL-3.0-or-later
//! What the rest of the API asks of health: queries, badges, the description of nodes, silencing and `allmetrics`.

use std::sync::Arc;

use nd_health::{Health, NodeCounts, ShownAlert};
use nd_http::ContentType;
use nd_model::{Chart, Host, Hosts};
use nd_text::JsonWriter;

use crate::data::AlertInfo;
use crate::endpoints::HealthCommands;
use crate::endpoints::describe::{AlertCounts, AlertFacts, HealthState};
use crate::selection::{self, AlertValue};
use crate::{Params, Reply};

/// [`Health`] in the words of the endpoints. The alerts of charts are those of `health.d`, as in C.
pub struct HealthFacts {
    pub health: Arc<Health>,
    pub hosts: Arc<Hosts>,
}

impl selection::Health for HealthFacts {
    fn alerts(&self, chart: &Arc<Chart>) -> Vec<AlertInfo> {
        let info = |alert: ShownAlert| AlertInfo {
            status: alert.status.name(),
            value: alert.value,
            units: alert.units,
            name: alert.name,
        };
        let alerts = self.health.alerts_of_chart(chart).into_iter();
        alerts.map(info).collect()
    }

    fn alert(&self, chart: &Arc<Chart>, name: &str) -> Option<AlertValue> {
        let mut alerts = self.health.alerts_of_chart(chart).into_iter();
        let alert = alerts.find(|alert| alert.name == name)?;
        Some(AlertValue {
            value: Some(alert.value),
            status: alert.status.name(),
            every: alert.every.into(),
            units: alert.units,
        })
    }

    /// Of all nodes: the answers only compare them with those of an earlier request.
    fn versions(&self) -> (u64, u64) {
        self.hosts.all().iter().fold((0, 0), |(hard, soft), host| {
            let of = self.health.versions(host);
            (hard + of.alerts, soft + of.events)
        })
    }
}

fn counts_of(counts: &NodeCounts) -> AlertCounts {
    let (own, others) = (&counts.of_health_d, &counts.of_alerts_d);
    AlertCounts {
        critical: u64::from(own.critical) + u64::from(others.critical),
        warning: u64::from(own.warning) + u64::from(others.warning),
        clear: u64::from(own.clear) + u64::from(others.clear),
        undefined: own.undefined.into(),
        uninitialized: own.uninitialized.into(),
    }
}

impl AlertFacts for HealthFacts {
    fn health(&self, host: &Arc<Host>) -> HealthState {
        if !self.health.is_host_on(host) {
            return HealthState::Disabled;
        }
        let counts = self.health.counts_of_host(host);
        if counts.has_changed_charts {
            HealthState::Initializing(counts_of(&counts))
        } else {
            HealthState::Online(counts_of(&counts))
        }
    }

    fn of_health_d(&self, host: &Arc<Host>) -> AlertCounts {
        let own = self.health.counts_of_host(host).of_health_d;
        AlertCounts {
            critical: own.critical.into(),
            warning: own.warning.into(),
            clear: own.clear.into(),
            undefined: own.undefined.into(),
            uninitialized: own.uninitialized.into(),
        }
    }

    fn versions(&self, host: &Arc<Host>) -> (u64, u64) {
        let of = self.health.versions(host);
        (of.alerts, of.events)
    }

    fn write_chart_alarms(&self, chart: &Arc<Chart>, json: &mut JsonWriter) {
        json.member_add_object("alarms");
        for alert in self.health.alerts_of_chart(chart) {
            json.member_add_object(&alert.name);
            json.member_add_string("id", &alert.name);
            json.member_add_string("status", alert.status.name());
            json.member_add_string("units", &alert.units);
            json.member_add_int64("duration", alert.every.into());
            json.object_close();
        }
        json.object_close();
    }
}

impl HealthCommands for HealthFacts {
    fn manage(&self, params: &Params) -> Reply {
        // `Health` reads a query string; the parameters without a value that are gone say nothing to it either
        let query: Vec<_> = params.iter().map(|(n, v)| format!("{n}={v}")).collect();
        let answer = self.health.manage(query.join("&").as_bytes());
        let kind = if answer.is_json {
            ContentType::Json
        } else {
            ContentType::TextPlain
        };
        Reply::new(kind, answer.text)
    }
}

impl HealthFacts {
    /// The alerts of a node, for the shell format of `allmetrics`.
    pub fn exporting(&self) -> nd_exporting::Alerts {
        let health = self.health.clone();
        Arc::new(move |host: &Host| {
            let alert = |alert: ShownAlert| nd_exporting::Alert {
                status: alert.status.name().into(),
                chart: alert.chart,
                name: alert.name,
                value: alert.value,
                units: alert.units,
            };
            health.alerts_of_host(host).into_iter().map(alert).collect()
        })
    }
}
