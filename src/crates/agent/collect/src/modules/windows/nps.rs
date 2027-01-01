// SPDX-License-Identifier: GPL-3.0-or-later
//! Network Policy Server, the RADIUS server of Windows: the objects `NPS Authentication Server` and
//! `NPS Accounting Server`.
//!
//! Their counters grow from the start of the service. Each count is drawn twice: as a rate, and as it is (`_total`).
//! "Server Up Time" and "Server Reset Time" are in seconds, although their help texts say hundredths of a second.
//!
//! A chart appears once all its counters were read. While the service is stopped the charts get gaps.

use nd_collect_framework::perf::{Object, Query, Reader, Row};

use super::{Collector, Env, ModuleDef, windows_module};
use crate::{ChartDef, Charts, Cx, Failure, Instance, Module, dim};

pub(super) const MODULE: ModuleDef = windows_module::<Nps>("PerflibNPS");

/// The charts of one of the two servers and its object: requests, packets, errors and uptime, then the totals of the
/// first three.
macro_rules! server {
    (
        $charts:ident, $object:ident, $name:literal, $family:literal,
        priorities: [$requests_at:literal, $packets_at:literal, $errors_at:literal, $uptime_at:literal],
        totals: [$requests_total_at:literal, $packets_total_at:literal, $errors_total_at:literal],
        requests: $requests:tt, errors: $errors:tt
    ) => {
        static $charts: [ChartDef<Row>; 7] = [
            server!(@rate $family, "requests", "requests and responses", "requests/s", $requests_at, STACKED_NO,
                $requests),
            server!(@rate $family, "packets", "packets", "packets/s", $packets_at, STACKED_NO,
                ["received" = "Packets Received", "sent" = "Packets Sent"]),
            server!(@rate $family, "errors", "packet errors", "packets/s", $errors_at, STACKED_YES, $errors),
            server!(@uptime $family, $uptime_at),
            server!(@total $family, "requests", "requests and responses", "requests", $requests_total_at, STACKED_NO,
                $requests),
            server!(@total $family, "packets", "packets", "packets", $packets_total_at, STACKED_NO,
                ["received" = "Packets Received", "sent" = "Packets Sent"]),
            server!(@total $family, "errors", "packet errors", "packets", $errors_total_at, STACKED_YES, $errors),
        ];

        static $object: Object = Object {
            name: $name,
            counters: server!(@counters $requests, $errors),
        };
    };
    (@counters [$($_r:literal = $request:literal),+], [$($_e:literal = $error:literal),+]) => {
        &[$($request,)+ "Packets Received", "Packets Sent", $($error,)+ "Server Up Time", "Server Reset Time"]
    };
    (@kind STACKED_NO) => { ChartDef::LINE };
    (@kind STACKED_YES) => { ChartDef::STACKED };
    // a chart waits for all its counters
    (@all $($counter:literal),+) => {
        Some(|r: &Row| [$($counter),+].iter().all(|counter| r.sample(counter).is_some()))
    };
    (@rate $family:literal, $id:literal, $title:literal, $units:literal, $priority:literal, $kind:ident,
        [$($dim:literal = $counter:literal),+]) => {
        ChartDef {
            type_id: "nps",
            id: concat!($family, "_", $id),
            context: concat!("nps.", $family, "_", $id),
            family: $family,
            title: concat!("NPS ", $family, " ", $title),
            units: $units,
            priority: $priority,
            when: server!(@all $($counter),+),
            dims: &[$(dim($dim).incremental(|r: &Row| r.raw($counter))),+],
            ..server!(@kind $kind)
        }
    };
    (@total $family:literal, $id:literal, $title:literal, $units:literal, $priority:literal, $kind:ident,
        [$($dim:literal = $counter:literal),+]) => {
        ChartDef {
            type_id: "nps",
            id: concat!($family, "_", $id, "_total"),
            context: concat!("nps.", $family, "_", $id, "_total"),
            family: $family,
            title: concat!("NPS ", $family, " ", $title, " since NPS start"),
            units: $units,
            priority: $priority,
            when: server!(@all $($counter),+),
            dims: &[$(dim($dim).absolute(|r: &Row| r.raw($counter))),+],
            ..server!(@kind $kind)
        }
    };
    (@uptime $family:literal, $priority:literal) => {
        ChartDef {
            type_id: "nps",
            id: concat!($family, "_uptime"),
            context: concat!("nps.", $family, "_uptime"),
            family: $family,
            title: concat!("NPS ", $family, " server uptime"),
            units: "seconds",
            priority: $priority,
            when: server!(@all "Server Up Time", "Server Reset Time"),
            dims: &[
                dim("uptime").absolute(|r: &Row| r.raw("Server Up Time")),
                dim("since_reset").absolute(|r: &Row| r.raw("Server Reset Time")),
            ],
            ..ChartDef::LINE
        }
    };
}

server! {
    AUTHENTICATION, AUTHENTICATION_OBJECT, "NPS Authentication Server", "authentication",
    priorities: [21357, 21358, 21359, 21360],
    totals: [21365, 21366, 21367],
    requests: [
        "requests" = "Access-Requests",
        "accepts" = "Access-Accepts",
        "rejects" = "Access-Rejects",
        "challenges" = "Access-Challenges"
    ],
    errors: [
        "bad_authenticators" = "Bad Authenticators",
        "dropped" = "Dropped Packets",
        "invalid" = "Invalid Requests",
        "malformed" = "Malformed Packets",
        "unknown_type" = "Unknown Type"
    ]
}

server! {
    ACCOUNTING, ACCOUNTING_OBJECT, "NPS Accounting Server", "accounting",
    priorities: [21361, 21362, 21363, 21364],
    totals: [21368, 21369, 21370],
    requests: [
        "requests" = "Accounting-Requests",
        "responses" = "Accounting-Responses"
    ],
    errors: [
        "bad_authenticators" = "Bad Authenticators",
        "dropped" = "Dropped Packets",
        "invalid" = "Invalid Requests",
        "malformed" = "Malformed Packets",
        "no_record" = "No Record",
        "unknown_type" = "Unknown Type"
    ]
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
        let objects = [&AUTHENTICATION_OBJECT, &ACCOUNTING_OBJECT];
        Ok(Box::new(Self {
            query: env.shared().perflib.query(&objects),
            servers: [
                server(&AUTHENTICATION_OBJECT, &AUTHENTICATION),
                server(&ACCOUNTING_OBJECT, &ACCOUNTING),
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
        let both = [&AUTHENTICATION_OBJECT, &ACCOUNTING_OBJECT].map(object);
        rig.setup.shared.machine.set(both);
        rig.collect().unwrap();

        let charts = rig.recorder.charts();
        assert_eq!(charts.len(), AUTHENTICATION.len() + ACCOUNTING.len());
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
        let server = &AUTHENTICATION_OBJECT;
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
    fn a_chart_waits_until_all_its_counters_are_there() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        let names = ["Packets Received", "Server Up Time", "Server Reset Time"];
        let part = FakeObject::new(AUTHENTICATION_OBJECT.name).counters(&names);
        rig.setup.shared.machine.set([part.row(&[1, 2, 3])]);
        rig.collect().unwrap();
        assert_eq!(rig.recorder.live(), ["nps.authentication_uptime"]);
    }
}
