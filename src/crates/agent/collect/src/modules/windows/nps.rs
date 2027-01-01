// SPDX-License-Identifier: GPL-3.0-or-later
//! Network Policy Server, the RADIUS server of Windows: the objects `NPS Authentication Server` and
//! `NPS Accounting Server`.
//!
//! Their counters grow from the start of the service. Each count is drawn twice: as a rate, and as it is (`_total`).
//! "Server Up Time" and "Server Reset Time" are in seconds, although their help texts say hundredths of a second.
//!
//! While the service is stopped the charts get gaps.

use nd_collect_framework::perf::{Object, Query, Reader, Row};

use super::tables::counter_charts;
use super::{Collector, Env, ModuleDef, windows_module};
use crate::{ChartDef, Charts, Cx, Failure, Instance, Module, dim};

pub(super) const MODULE: ModuleDef = windows_module::<Nps>("PerflibNPS");

static AUTHENTICATION: Object = Object {
    name: "NPS Authentication Server",
    counters: AUTHENTICATION_COUNTERS,
};

counter_charts! {
    type_id: "nps", contexts: "nps.", rates: Row::raw, gauges: Row::raw,
    static AUTHENTICATION_CHARTS, AUTHENTICATION_COUNTERS;
    rate "authentication_requests", "authentication", 21357, "requests/s", "NPS authentication requests and responses":
        "requests" = "Access-Requests",
        "accepts" = "Access-Accepts",
        "rejects" = "Access-Rejects",
        "challenges" = "Access-Challenges";
    rate "authentication_packets", "authentication", 21358, "packets/s", "NPS authentication packets":
        "received" = "Packets Received",
        "sent" = "Packets Sent";
    stacked "authentication_errors", "authentication", 21359, "packets/s", "NPS authentication packet errors":
        "bad_authenticators" = "Bad Authenticators",
        "dropped" = "Dropped Packets",
        "invalid" = "Invalid Requests",
        "malformed" = "Malformed Packets",
        "unknown_type" = "Unknown Type";
    gauge "authentication_uptime", "authentication", 21360, "seconds", "NPS authentication server uptime":
        "uptime" = "Server Up Time",
        "since_reset" = "Server Reset Time";
    gauge "authentication_requests_total", "authentication", 21365, "requests", "NPS authentication requests and responses since NPS start":
        "requests" = "Access-Requests",
        "accepts" = "Access-Accepts",
        "rejects" = "Access-Rejects",
        "challenges" = "Access-Challenges";
    gauge "authentication_packets_total", "authentication", 21366, "packets", "NPS authentication packets since NPS start":
        "received" = "Packets Received",
        "sent" = "Packets Sent";
    stacked_gauge "authentication_errors_total", "authentication", 21367, "packets", "NPS authentication packet errors since NPS start":
        "bad_authenticators" = "Bad Authenticators",
        "dropped" = "Dropped Packets",
        "invalid" = "Invalid Requests",
        "malformed" = "Malformed Packets",
        "unknown_type" = "Unknown Type";
}

static ACCOUNTING: Object = Object {
    name: "NPS Accounting Server",
    counters: ACCOUNTING_COUNTERS,
};

counter_charts! {
    type_id: "nps", contexts: "nps.", rates: Row::raw, gauges: Row::raw,
    static ACCOUNTING_CHARTS, ACCOUNTING_COUNTERS;
    rate "accounting_requests", "accounting", 21361, "requests/s", "NPS accounting requests and responses":
        "requests" = "Accounting-Requests",
        "responses" = "Accounting-Responses";
    rate "accounting_packets", "accounting", 21362, "packets/s", "NPS accounting packets":
        "received" = "Packets Received",
        "sent" = "Packets Sent";
    stacked "accounting_errors", "accounting", 21363, "packets/s", "NPS accounting packet errors":
        "bad_authenticators" = "Bad Authenticators",
        "dropped" = "Dropped Packets",
        "invalid" = "Invalid Requests",
        "malformed" = "Malformed Packets",
        "no_record" = "No Record",
        "unknown_type" = "Unknown Type";
    gauge "accounting_uptime", "accounting", 21364, "seconds", "NPS accounting server uptime":
        "uptime" = "Server Up Time",
        "since_reset" = "Server Reset Time";
    gauge "accounting_requests_total", "accounting", 21368, "requests", "NPS accounting requests and responses since NPS start":
        "requests" = "Accounting-Requests",
        "responses" = "Accounting-Responses";
    gauge "accounting_packets_total", "accounting", 21369, "packets", "NPS accounting packets since NPS start":
        "received" = "Packets Received",
        "sent" = "Packets Sent";
    stacked_gauge "accounting_errors_total", "accounting", 21370, "packets", "NPS accounting packet errors since NPS start":
        "bad_authenticators" = "Bad Authenticators",
        "dropped" = "Dropped Packets",
        "invalid" = "Invalid Requests",
        "malformed" = "Malformed Packets",
        "no_record" = "No Record",
        "unknown_type" = "Unknown Type";
}

struct Server {
    reader: Reader,
    charts: Charts<Row>,
}

struct Nps {
    query: Query,
    servers: [Server; 2],
}

impl Collector for Nps {
    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        let server = |object, charts: &'static [ChartDef<Row>]| Server {
            reader: Reader::new(object),
            charts: env.table(charts).charts(Instance::default()),
        };
        let objects = [&AUTHENTICATION, &ACCOUNTING];
        Ok(Box::new(Self {
            query: env.shared().perflib.query(&objects),
            servers: [
                server(&AUTHENTICATION, AUTHENTICATION_CHARTS),
                server(&ACCOUNTING, ACCOUNTING_CHARTS),
            ],
        }))
    }
}

impl Module for Nps {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let snapshot = self.query.read(cx.tick.uptime)?;
        for server in &mut self.servers {
            // without the object the charts stay and get a gap
            let Some(row) = server.reader.read(&snapshot)?.and_then(<[Row]>::first) else {
                continue;
            };
            // the service started again, and so did its counters
            if row.is_new() {
                server.charts.restart_rates();
            }
            server.charts.update(cx, row);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use nd_collect_framework::perf::FakeObject;

    use super::*;
    use crate::modules::windows::Rig;

    /// The counter at place `n` reads `n`.
    fn object(object: &Object) -> FakeObject {
        let values: Vec<_> = (0..object.counters.len() as u64).collect();
        let counters = FakeObject::new(object.name).counters(object.counters);
        counters.row(&values)
    }

    #[test]
    fn every_chart_of_both_servers_is_made_at_the_first_tick() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        let both = [&AUTHENTICATION, &ACCOUNTING].map(object);
        rig.setup.shared.machine.set(both);
        rig.collect().unwrap();

        let charts = rig.recorder.charts();
        assert_eq!(
            charts.len(),
            AUTHENTICATION_CHARTS.len() + ACCOUNTING_CHARTS.len()
        );
        // the places of C, one for each chart
        let mut priorities: Vec<_> = charts.values().map(|chart| chart.priority).collect();
        priorities.sort_unstable();
        assert_eq!(priorities, (21357..=21370).collect::<Vec<_>>());
        for (id, chart) in &charts {
            assert_eq!(chart.module, "PerflibNPS", "{id}");
            assert!(chart.dimensions.iter().all(|d| d.value.is_some()), "{id}");
        }
        let total = &charts["nps.accounting_requests_total"];
        assert_eq!(
            total.title,
            "NPS accounting requests and responses since NPS start"
        );
        assert_eq!(total.value("responses"), Some(1));
    }

    #[test]
    fn a_stopped_service_gives_a_gap_and_no_rate_when_it_is_back() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        let server = &AUTHENTICATION;
        rig.setup.shared.machine.set([object(server)]);
        rig.collect().unwrap();
        let chart = |rig: &Rig| rig.recorder.chart("nps.authentication_packets").unwrap();
        let before = chart(&rig);

        rig.setup.shared.machine.set([]);
        rig.after(1).unwrap();
        let gone = chart(&rig);
        assert_eq!((gone.updates, gone.obsolete), (before.updates, false));

        rig.setup.shared.machine.set([object(server)]);
        rig.after(1).unwrap();
        let back = chart(&rig);
        assert_eq!(back.updates, before.updates + 1);
        assert_eq!(back.restarts, before.restarts + 1);
    }

    #[test]
    fn a_counter_that_is_not_there_is_a_gap_and_a_chart_needs_one() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        let names = ["Packets Received", "Server Up Time", "Server Reset Time"];
        let part = FakeObject::new(AUTHENTICATION.name).counters(&names);
        rig.setup.shared.machine.set([part.row(&[1, 2, 3])]);
        rig.collect().unwrap();
        let packets = rig
            .recorder
            .chart("nps.authentication_packets_total")
            .unwrap();
        assert_eq!(packets.value("received"), Some(1));
        assert_eq!(packets.value("sent"), None);
        assert!(rig.recorder.chart("nps.authentication_errors").is_none());
    }
}
