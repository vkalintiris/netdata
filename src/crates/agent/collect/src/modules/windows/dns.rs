// SPDX-License-Identifier: GPL-3.0-or-later
//! The DNS server of Windows: the object `DNS`.
//!
//! It counts events as running totals in plain numbers, which the charts turn into rates. A counter of another type than
//! the chart expects is a gap.

use nd_collect_framework::perf::{CounterType, Object, Row};

use super::tables::counter_charts;
use super::{Collector, Env, ModuleDef, OneRow, windows_module};
use crate::{ChartDef, Charts, Cx, Failure, Instance, Module, Value, dim};

pub(super) const MODULE: ModuleDef = windows_module::<Dns>("PerflibDNS");

static OBJECT: Object = Object {
    name: "DNS",
    counters: COUNTERS,
};

counter_charts! {
    type_id: "dns_server", contexts: "windows.dns.", rates: total, gauges: amount,
    static CHARTS, COUNTERS;
    stacked "queries", "dns", 21333, "queries/s", "DNS queries received":
        "tcp" ("TCP") = "TCP Query Received",
        "udp" ("UDP") = "UDP Query Received";
    stacked "responses", "dns", 21334, "responses/s", "DNS responses sent":
        "tcp" ("TCP") = "TCP Response Sent",
        "udp" ("UDP") = "UDP Response Sent";
    rate "query_handling", "dns", 21335, "queries/s", "DNS queries dropped":
        "dropped_total" ("Dropped total") = "Query Dropped Total",
        "dropped_policy" ("Dropped by policy") = "Query Dropped By Policy",
        "dropped_rate_limiting" ("Dropped by rate limiting") = "Query Dropped By Response Rate Limiting",
        "dropped_send" ("Dropped on send") = "Query Dropped Send",
        "dropped_bad_socket" ("Dropped on bad socket") = "Query Dropped Bad Socket";
    rate "suppressed_responses", "dns", 21336, "responses/s", "DNS responses suppressed":
        "suppressed" ("Suppressed") = "Responses Suppressed";
    rate "recursive_queries", "dns", 21338, "queries/s", "DNS recursive queries":
        "queries" ("Queries") = "Recursive Queries",
        "failures" ("Failures") = "Recursive Query Failure";
    rate "recursive_send_timeouts", "dns", 21339, "timeouts/s", "DNS recursive send timeouts":
        "timeouts" ("Timeouts") = "Recursive Send TimeOuts";
    rate "zone_transfer_requests_received", "dns", 21340, "requests/s", "DNS zone transfer requests received":
        "axfr" ("AXFR") = "AXFR Request Received",
        "ixfr" ("IXFR") = "IXFR Request Received";
    rate "zone_transfer_requests_sent", "dns", 21341, "requests/s", "DNS zone transfer requests sent":
        "axfr" ("AXFR") = "AXFR Request Sent",
        "ixfr" ("IXFR") = "IXFR Request Sent",
        "soa" ("SOA") = "Zone Transfer SOA Request Sent";
    rate "zone_transfer_responses_received", "dns", 21342, "responses/s", "DNS zone transfer responses received":
        "axfr" ("AXFR") = "AXFR Response Received",
        "ixfr" ("IXFR") = "IXFR Response Received";
    rate "zone_transfer_success_received", "dns", 21343, "transfers/s", "DNS zone transfers completed on secondary":
        "axfr" ("AXFR") = "AXFR Success Received",
        "ixfr_tcp" ("IXFR over TCP") = "IXFR TCP Success Received",
        "ixfr_udp" ("IXFR over UDP") = "IXFR UDP Success Received";
    rate "zone_transfer_success_sent", "dns", 21344, "transfers/s", "DNS zone transfers completed on primary":
        "axfr" ("AXFR") = "AXFR Success Sent",
        "ixfr" ("IXFR") = "IXFR Success Sent";
    rate "zone_transfer_failures", "dns", 21345, "failures/s", "DNS zone transfer failures":
        "failures" ("Failures") = "Zone Transfer Failure";
    rate "notify_received", "dns", 21346, "notifications/s", "DNS notifications received":
        "received" ("Received") = "Notify Received";
    rate "notify_sent", "dns", 21347, "notifications/s", "DNS notifications sent":
        "sent" ("Sent") = "Notify Sent";
    rate "dynamic_updates", "dns", 21348, "updates/s", "DNS dynamic update events":
        "no_operation" ("No operation") = "Dynamic Update NoOperation",
        "written" ("Written to database") = "Dynamic Update Written to Database",
        "rejected" ("Rejected") = "Dynamic Update Rejected",
        "timed_out" ("Timed out") = "Dynamic Update TimeOuts",
        "secure_received" ("Secure update received") = "Secure Update Received",
        "secure_failure" ("Secure update failures") = "Secure Update Failure";
    rate "unmatched_responses", "dns", 21351, "responses/s", "DNS unmatched responses":
        "unmatched" ("Unmatched") = "Unmatched Responses Received";
    rate "wins_lookups", "dns", 21352, "lookups/s", "DNS WINS lookups received":
        "forward" ("Forward") = "WINS Lookup Received",
        "reverse" ("Reverse") = "WINS Reverse Lookup Received";
    rate "wins_responses", "dns", 21353, "responses/s", "DNS WINS responses sent":
        "forward" ("Forward") = "WINS Response Sent",
        "reverse" ("Reverse") = "WINS Reverse Response Sent";
    gauge "remote_queries", "dns", 21337, "queries", "DNS remote queries in flight":
        "in_flight" ("In flight") = "Total Remote Inflight Queries";
    gauge "dynamic_updates_queued", "dns", 21349, "updates", "DNS dynamic updates queued":
        "queued" ("Queued") = "Dynamic Update Queued";
    gauge "memory_used", "dns", 21350, "bytes", "DNS server memory used":
        "caching" ("Caching") = "Caching Memory",
        "database_node" ("Database node") = "Database Node Memory",
        "nbstat" ("NetBIOS statistics") = "Nbstat Memory",
        "record_flow" ("Record flow") = "Record Flow Memory",
        "tcp_message" ("TCP message") = "TCP Message Memory",
        "udp_message" ("UDP message") = "UDP Message Memory";
}

/// A number that only grows.
fn total(row: &Row, counter: &str) -> Value {
    let types = [
        CounterType::RAWCOUNT,
        CounterType::LARGE_RAWCOUNT,
        CounterType::COUNTER,
        CounterType::BULK_COUNT,
    ];
    of_types(row, counter, &types)
}

/// How much there is now.
fn amount(row: &Row, counter: &str) -> Value {
    let types = [CounterType::RAWCOUNT, CounterType::LARGE_RAWCOUNT];
    of_types(row, counter, &types)
}

fn of_types(row: &Row, counter: &str, types: &[CounterType]) -> Value {
    let sample = row.sample(counter);
    let sample = sample.filter(|sample| types.contains(&sample.kind));
    Value::or_gap(sample.map(|sample| sample.value))
}

struct Dns {
    server: OneRow,
    charts: Charts<Row>,
}

impl Collector for Dns {
    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        Ok(Box::new(Self {
            server: OneRow::new(env, &OBJECT),
            charts: env.table(CHARTS).charts(Instance::default()),
        }))
    }
}

impl Module for Dns {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        // without the object the charts stay and get a gap
        let Some(server) = self.server.read(cx)? else {
            return Ok(());
        };
        if server.is_new() {
            self.charts.restart_rates();
        }
        self.charts.update(cx, server);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use nd_collect_framework::perf::FakeObject;

    use super::*;
    use crate::modules::windows::Rig;

    /// A server whose counter at place `n` reads `n`.
    fn object() -> FakeObject {
        let values: Vec<_> = (0..COUNTERS.len() as u64).collect();
        FakeObject::new(OBJECT.name).counters(COUNTERS).row(&values)
    }

    #[test]
    fn every_chart_of_the_table_is_made_at_the_first_tick() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        // the server is not installed
        rig.collect().unwrap();
        assert!(rig.recorder.live().is_empty());

        rig.setup.shared.machine.set([object()]);
        // names are read again at most once a minute
        rig.after(60).unwrap();

        let charts = rig.recorder.charts();
        assert_eq!(charts.len(), CHARTS.len());
        // the places of C, one for each chart
        let mut priorities: Vec<_> = charts.values().map(|chart| chart.priority).collect();
        priorities.sort_unstable();
        assert_eq!(priorities, (21333..=21353).collect::<Vec<_>>());
        for (id, chart) in &charts {
            assert_eq!(chart.module, "PerflibDNS", "{id}");
            assert!(id.starts_with("dns_server."), "{id}");
            assert!(chart.context.starts_with("windows.dns."), "{id}");
            assert!(chart.dimensions.iter().all(|d| d.value.is_some()), "{id}");
        }
        let queries = &charts["dns_server.queries"];
        assert_eq!(queries.dimension("udp").unwrap().name, "UDP");
        assert_eq!(queries.value("udp"), Some(1));
    }

    #[test]
    fn a_counter_of_an_unexpected_type_is_a_gap() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        let server = FakeObject::new(OBJECT.name)
            .counter("TCP Query Received", CounterType::ELAPSED_TIME)
            .counter("UDP Query Received", CounterType::COUNTER)
            .counter("Caching Memory", CounterType::COUNTER)
            .row(&[5, 6, 7]);
        rig.setup.shared.machine.set([server]);
        rig.collect().unwrap();

        assert_eq!(rig.recorder.live(), ["dns_server.queries"]);
        let queries = rig.recorder.chart("dns_server.queries").unwrap();
        assert_eq!(
            (queries.value("tcp"), queries.value("udp")),
            (None, Some(6))
        );
    }
}
