// SPDX-License-Identifier: GPL-3.0-or-later
use std::path::Path;

use nd_collect_framework::{
    Algorithm,
    perf::{CounterType, FakeObject},
};

use super::*;
use crate::modules::windows::Rig;

fn start() -> Rig {
    Rig::start(&MODULE, Path::new(""), []).unwrap()
}

/// The value that the counter at this place of its object has.
fn numbered(counters: &[&str]) -> Vec<u64> {
    (100..).take(counters.len()).collect()
}

fn service(of: &Object) -> FakeObject {
    FakeObject::new(of.name)
        .counters(of.counters)
        .row(&numbered(of.counters))
}

fn instances(of: &Object, names: &[&str]) -> FakeObject {
    let values = numbered(of.counters);
    let object = FakeObject::new(of.name).counters(of.counters);
    names
        .iter()
        .fold(object, |object, name| object.instance(name, &values))
}

const TIMES: [&str; 3] = ["LDAP Read Time", "LDAP Search Time", "LDAP Write Time"];

/// The processes with counters of these types; `step` is 0 and then 1. At the second time each average is over as many
/// requests as the number of its counter, and takes as many microseconds.
fn processes(step: u64, time: CounterType, rate: CounterType, name: &str) -> FakeObject {
    let mut object = FakeObject::new(KINDS[0].object.name);
    let mut values = Vec::new();
    for (counter, number) in TIMES.iter().zip(100..) {
        object = object
            .counter(counter, time)
            .counter("base", CounterType::AVERAGE_BASE);
        // ticks of 100 ns, or milliseconds
        let sum = match time {
            CounterType::AVERAGE_TIMER => number * number * 10,
            CounterType::AVERAGE_BULK => number * number / 1000,
            _ => number,
        };
        values.extend([step * sum, step * number]);
    }
    for (counter, number) in KINDS[0].object.counters.iter().zip(100..).skip(3) {
        object = object.counter(counter, rate);
        values.push(number);
    }
    object.instance(name, &values)
}

fn all(step: u64) -> Vec<FakeObject> {
    let mut objects: Vec<_> = SERVICES.iter().map(|of| service(&of.object)).collect();
    let time = CounterType::AVERAGE_TIMER;
    objects.push(processes(step, time, CounterType::COUNTER, "x"));
    let others = KINDS.iter().skip(1);
    objects.extend(others.map(|kind| instances(&kind.object, &["x"])));
    objects
}

/// The charts of C: `chart context family priority [units] dimension=value*multiplier/divisor`, with `+` for a rate. The
/// chart of an instance is `group:metric`.
///
/// One divisor is not that of C: `avg_auth_latency` is in milliseconds, as the other latencies of the proxy.
const OF_C: &str = include_str!("of_c.txt");

/// The hash of the instance `x`, as `XXH3_64bits()` of the C library makes it.
const HASH_OF_X: &str = "eaf06c6480b2cd11";

#[test]
fn charts_are_those_of_c() {
    let mut rig = start();
    for step in [0, 1] {
        rig.setup.shared.machine.set(all(step));
        rig.after(10).unwrap();
    }

    let charts = rig.recorder.charts();
    assert_eq!(charts.len(), OF_C.lines().count());
    for line in OF_C.lines() {
        let (name, about) = line.split_once(' ').unwrap();
        let (id, label) = match name.split_once(':') {
            Some((group, metric)) => {
                let label = KINDS.iter().find(|kind| kind.group == group).unwrap().label;
                let id = format!("exchange.exchange_{group}_x_{metric}_{HASH_OF_X}");
                (id, Some((label, "x")))
            }
            None => (format!("exchange.{name}"), None),
        };
        let chart = charts.get(&id).expect(&id);

        let context = chart.context.strip_prefix("exchange.").expect(&id);
        let mut is = format!(
            "{context} {} {} [{}]",
            chart.family, chart.priority, chart.units
        );
        for dimension in &chart.dimensions {
            let rate = match dimension.algorithm {
                Algorithm::Absolute => "",
                Algorithm::Incremental => "+",
                other => panic!("{id}: {other:?}"),
            };
            let value = dimension.value.expect(&id);
            is += &format!(
                " {}={value}*{}/{}{rate}",
                dimension.id, dimension.multiplier, dimension.divisor
            );
        }
        is += &format!(" | {}", chart.title);
        assert_eq!(is, about, "{id}");

        assert_eq!(
            (&*chart.plugin, &*chart.module),
            ("windows.plugin", "PerflibExchange")
        );
        let labels: Vec<_> = chart.labels.iter().map(|l| (&*l.name, &*l.value)).collect();
        assert_eq!(labels, label.into_iter().collect::<Vec<_>>(), "{id}");
    }
}

/// The chart of a metric of the process `p`.
fn of_process(rig: &Rig, metric: &str) -> Option<nd_collect_framework::Recorded> {
    let start = format!("exchange.exchange_ad_access_p_{metric}_");
    let charts = rig.recorder.charts();
    let mut found = charts.into_iter().filter(|(id, _)| id.starts_with(&start));
    found.next().map(|(_, chart)| chart)
}

#[test]
fn the_charts_of_ldap_go_by_the_types_of_the_counters() {
    // what each chart shows at the second time, and how it is stored
    let of = |time, rate| {
        let mut rig = start();
        for step in [0, 1] {
            let processes = processes(step, time, rate, "p");
            rig.setup.shared.machine.set([processes]);
            rig.after(10).unwrap();
        }
        [
            "ldap_read_time_sec",
            "ldap_read_operations_total",
            "ldap_timeout_errors_total",
            "ldap_long_running_ops_per_sec",
        ]
        .map(|metric| {
            let chart = of_process(&rig, metric)?;
            let dimension = chart.dimensions.first()?;
            let kind = (dimension.algorithm, dimension.divisor);
            Some((dimension.value?, kind.0, kind.1))
        })
    };
    use Algorithm::{Absolute, Incremental};

    assert_eq!(
        of(CounterType::AVERAGE_BULK, CounterType::LARGE_RAWCOUNT),
        [
            // 10 ms over 100 requests
            Some((100, Absolute, 1_000_000)),
            Some((100, Incremental, 1)),
            Some((103, Absolute, 1)),
            Some((104, Absolute, 60)),
        ]
    );
    assert_eq!(
        of(CounterType::LARGE_RAWCOUNT, CounterType::BULK_COUNT),
        [
            // milliseconds as they are, and nothing counts the requests
            Some((100_000, Absolute, 1_000_000)),
            None,
            Some((103, Incremental, 1)),
            Some((104, Incremental, 1)),
        ]
    );
    // types that are not expected make no chart
    assert_eq!(
        of(CounterType::ELAPSED_TIME, CounterType::ELAPSED_TIME),
        [None; 4]
    );
}

#[test]
fn sums_have_no_charts_and_instances_that_are_gone_end() {
    let mut rig = start();
    let machine = rig.setup.shared.machine.clone();
    let [_, _, workloads, queues] = &KINDS;
    machine.set([
        instances(&workloads.object, &["_Total", "total", "w 1"]),
        instances(&queues.object, &["_Total", "Total", "Low"]),
    ]);
    rig.collect().unwrap();
    let ids = |rig: &Rig| rig.recorder.live();
    let with = |rig: &Rig, part: &str| ids(rig).iter().filter(|id| id.contains(part)).count();
    // only the queues have a sum with the name `total`
    assert_eq!(with(&rig, "_workload_total_"), 5);
    assert_eq!(with(&rig, "_workload_w_1_"), 5);
    assert_eq!(with(&rig, "_transport_queues_Low_"), 19);
    assert_eq!(ids(&rig).len(), 29);

    // without the object nothing is known
    machine.set([instances(&queues.object, &["Low"])]);
    rig.after(10).unwrap();
    assert_eq!(ids(&rig).len(), 29);

    machine.set([instances(&workloads.object, &["w 1"])]);
    rig.after(10).unwrap();
    assert_eq!(ids(&rig).len(), 24);
    assert_eq!(with(&rig, "_workload_total_"), 0);
}
