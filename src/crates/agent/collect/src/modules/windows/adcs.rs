// SPDX-License-Identifier: GPL-3.0-or-later
//! Active Directory Certificate Services: the object `Certification Authority`, with an instance for each authority
//! (and `_Total`, which is left out).

use nd_collect_framework::perf::{Object, Query, Reader, Row};

use super::tables::counter_charts;
use super::{Collector, Env, ModuleDef, windows_module};
use crate::{ChartDef, Charts, Cx, Devices, Failure, Instance, Module, Table, dim};

pub(super) const MODULE: ModuleDef = windows_module::<Authorities>("PerflibADCS");

static OBJECT: Object = Object {
    name: "Certification Authority",
    counters: COUNTERS,
};

// `{}` is the name of the instance.
counter_charts! {
    type_id: "adcs", contexts: "adcs.cert_", rates: Row::raw, gauges: Row::raw,
    static CHARTS, COUNTERS;
    rate "cert_{}_requests" in "requests", "requests", 21185, "requests/s", "Certificate requests processed":
        "requests" = "Requests/sec";
    gauge "cert_{}_request_processing_time" in "request_processing_time", "requests", 21186, "seconds", "Certificate last request processing time":
        "processing_time" = "Request processing time (ms)" * 1 / 1000;
    rate "cert_{}_retrievals" in "retrievals", "retrievals", 21187, "retrievals/s", "Total of certificate retrievals":
        "retrievals" = "Retrievals/sec";
    rate "cert_{}_failed_requests" in "failed_requests", "requests", 21188, "requests/s", "Certificate failed requests processed":
        "failed" = "Failed Requests/sec";
    rate "cert_{}_issued_requests" in "issued_requests", "requests", 21189, "requests/s", "Certificate issued requests processed":
        "issued" = "Issued Requests/sec";
    rate "cert_{}_pending_requests" in "pending_requests", "requests", 21190, "requests/s", "Certificate pending requests processed":
        "pending" = "Pending Requests/sec";
    rate "cert_{}_challenge_responses" in "challenge_responses", "responses", 21191, "responses/s", "Certificate challenge responses":
        "challenge" = "Challenge Responses/sec";
    gauge "cert_{}_retrievals_processing_time" in "retrieval_processing_time", "retrievals", 21192, "seconds", "Certificate last retrieval processing time":
        "processing_time" = "Retrieval processing time (ms)" * 1 / 1000;
    gauge "cert_{}_request_cryptographic_signing_time" in "request_cryptographic_signing_time", "timings", 21193, "seconds", "Certificate last signing operation request time":
        "signing_time" = "Request cryptographic signing time (ms)" * 1 / 1000;
    gauge "cert_{}_request_policy_module_processing_time" in "request_policy_module_processing", "timings", 21194, "seconds", "Certificate last policy module processing request time":
        "processing_time" = "Request policy module processing time (ms)" * 1 / 1000;
    gauge "cert_{}_challenge_response_processing_time" in "challenge_response_processing_time", "timings", 21195, "seconds", "Certificate last challenge response time":
        "processing_time" = "Challenge Response processing time (ms)" * 1 / 1000;
    rate "cert_{}_signed_certificate_timestamp_lists" in "signed_certificate_timestamp_lists", "timings", 21196, "lists/s", "Certificate Signed Certificate Timestamp Lists processed":
        "signed_timestamp_list" = "Signed Certificate Timestamp Lists/sec";
    gauge "cert_{}_signed_certificate_timestamp_list_processing_time" in "signed_certificate_timestamp_list_processing_time", "timings", 21197, "seconds", "Certificate last Signed Certificate Timestamp List process time":
        "list" = "Signed Certificate Timestamp List processing time (ms)" * 1 / 1000;
}

struct Authorities {
    query: Query,
    reader: Reader,
    table: Table<Row>,
    authorities: Devices<String, Charts<Row>>,
}

impl Collector for Authorities {
    const EVERY: u32 = 10;

    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        Ok(Box::new(Self {
            query: env.shared().perflib.query(&[&OBJECT]),
            reader: Reader::new(&OBJECT),
            table: env.table(CHARTS),
            authorities: Devices::default(),
        }))
    }
}

impl Module for Authorities {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let snapshot = self.query.read(cx.tick.uptime)?;
        // without the object the charts stay and get a gap
        let Some(rows) = self.reader.read(&snapshot)? else {
            return Ok(());
        };
        let table = &self.table;
        self.authorities.scan(|authorities| {
            for row in rows.iter().filter(|row| !row.is_total()) {
                let new = || table.charts(Instance::new(row.name()).label("cert", row.name()));
                let charts = authorities.visit(row.name(), new);
                if row.is_new() {
                    charts.restart_rates();
                }
                charts.update(cx, row);
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use nd_collect_framework::perf::FakeObject;

    use super::*;
    use crate::modules::windows::Rig;

    /// The counter at place `n` of each instance reads `n`.
    fn object(instances: &[&str]) -> FakeObject {
        let values: Vec<_> = (0..COUNTERS.len() as u64).collect();
        let object = FakeObject::new(OBJECT.name).counters(COUNTERS);
        let add = |object: FakeObject, name: &&str| object.instance(name, &values);
        instances.iter().fold(object, add)
    }

    #[test]
    fn every_authority_has_the_charts_of_the_table() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        rig.setup
            .shared
            .machine
            .set([object(&["lab CA", "_Total"])]);
        rig.collect().unwrap();

        let charts = rig.recorder.charts();
        assert_eq!(charts.len(), CHARTS.len());
        // the places of C, one for each chart
        let mut priorities: Vec<_> = charts.values().map(|chart| chart.priority).collect();
        priorities.sort_unstable();
        assert_eq!(priorities, (21185..=21197).collect::<Vec<_>>());
        for (id, chart) in &charts {
            assert_eq!(chart.module, "PerflibADCS", "{id}");
            assert_eq!(chart.label("cert"), Some("lab CA"), "{id}");
            assert!(chart.dimensions.iter().all(|d| d.value.is_some()), "{id}");
        }
        let time = &charts["adcs.cert_lab CA_request_processing_time"];
        assert_eq!(time.context, "adcs.cert_request_processing_time");
        assert_eq!(time.dimension("processing_time").unwrap().divisor, 1000);
    }

    #[test]
    fn the_charts_of_an_authority_end_with_it() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        rig.setup.shared.machine.set([object(&["one", "two"])]);
        rig.collect().unwrap();
        assert_eq!(rig.recorder.live().len(), 2 * CHARTS.len());

        rig.setup.shared.machine.set([object(&["two"])]);
        rig.after(10).unwrap();
        let live = rig.recorder.live();
        assert_eq!(live.len(), CHARTS.len());
        assert!(live.iter().all(|id| id.starts_with("adcs.cert_two_")));

        // a stopped service ends nothing
        rig.setup.shared.machine.set([]);
        rig.after(10).unwrap();
        assert_eq!(rig.recorder.live().len(), CHARTS.len());
    }
}
