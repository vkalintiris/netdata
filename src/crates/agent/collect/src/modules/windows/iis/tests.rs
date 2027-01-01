// SPDX-License-Identifier: GPL-3.0-or-later
use std::path::Path;

use nd_collect_framework::perf::{CounterType, FakeObject, Object};

use super::*;
use crate::modules::windows::Rig;

/// Every instance has `value` in every counter; a share has 100 times that as its base.
fn object(object: &Object, instances: &[(&str, u64)]) -> FakeObject {
    let mut made = FakeObject::new(object.name);
    for counter in object.counters {
        if counter.starts_with('%') {
            made = made.counter(counter, CounterType::SAMPLE_FRACTION);
            made = made.counter("Not Displayed", CounterType::SAMPLE_BASE);
        } else {
            made = made.counters(&[counter]);
        }
    }
    for (name, value) in instances {
        let values: Vec<u64> = object
            .counters
            .iter()
            .flat_map(|counter| {
                if counter.starts_with('%') {
                    vec![*value, value * 100]
                } else {
                    vec![*value]
                }
            })
            .collect();
        made = made.instance(name, &values);
    }
    made
}

type Instances<'a> = &'a [(&'a str, u64)];

fn set(rig: &Rig, sites: Instances<'_>, pools: Instances<'_>, workers: Instances<'_>) {
    rig.setup.shared.machine.set([
        object(&sites::SITES, sites),
        object(&pools::POOLS, pools),
        object(&workers::WORKERS, workers),
        object(&cache::CACHE, &[("_Total", 4)]),
    ]);
}

fn value(rig: &Rig, chart: &str, dimension: &str) -> Option<i64> {
    let chart = rig.recorder.chart(&format!("iis.{chart}"));
    chart.expect("a chart").value(dimension)
}

#[test]
fn a_server_has_every_chart_of_the_tables() {
    let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
    // in units of 100 ns from 1601; about a thousand seconds before the clock of the fake machine
    let started = pools::TO_1970 + 1_699_999_000 * 10_000_000;
    let sites = [("_Total", 9), ("Default Web Site", 2)];
    set(&rig, &sites, &[("pool", started)], &[("7_pool", 3)]);
    rig.collect().unwrap();
    // the shares of the workers need two reads
    set(&rig, &sites, &[("pool", started)], &[("7_pool", 5)]);
    rig.after(1).unwrap();

    let sites = sites::SITE_CHARTS
        .iter()
        .map(|d| (d.id, d.priority, d.dims.len()));
    let pools = pools::POOL_CHARTS
        .iter()
        .map(|d| (d.id, d.priority, d.dims.len()));
    let workers = workers::WORKER_CHARTS
        .iter()
        .map(|d| (d.id, d.priority, d.dims.len()));
    let cache = cache::CACHE_CHARTS
        .iter()
        .map(|d| (d.id, d.priority, d.dims.len()));
    let mut charts = 0;
    let named = sites
        .map(|c| (c, "Default_Web_Site"))
        .chain(pools.chain(workers).map(|c| (c, "pool")))
        .chain(cache.map(|c| (c, "")));
    for ((id, priority, dimensions), name) in named {
        let id = format!("iis.{}", id.replace("{}", name));
        let chart = rig.recorder.chart(&id).unwrap_or_else(|| panic!("{id}"));
        assert_eq!(
            (chart.priority, chart.module.as_str()),
            (priority, "PerflibWebService")
        );
        assert_eq!(chart.dimensions.len(), dimensions, "{id}");
        assert!(chart.dimensions.iter().all(|d| d.value.is_some()), "{id}");
        charts += 1;
    }
    assert_eq!(rig.recorder.live().len(), charts);
    assert_eq!(charts, 18 + 10 + 32 + 20);

    assert_eq!(
        value(&rig, "website_Default_Web_Site_requests_rate", "requests"),
        Some(32)
    );
    let site = rig
        .recorder
        .chart("iis.website_Default_Web_Site_traffic")
        .unwrap();
    assert_eq!(site.label("website"), Some("Default Web Site"));
    // 1,700,000,001 s is the time of the second read
    assert_eq!(
        value(&rig, "application_pool_pool_current_uptime", "uptime"),
        Some(10_010_000)
    );
    // one response in a hundred
    assert_eq!(
        value(&rig, "iis_worker_pool_http_responses", "404"),
        Some(10_000)
    );
}

#[test]
fn the_state_of_a_pool_is_one_of_seven() {
    let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
    set(&rig, &[], &[("pool", 3)], &[]);
    rig.collect().unwrap();
    let chart = rig
        .recorder
        .chart("iis.application_pool_pool_current_state")
        .unwrap();
    let states: Vec<_> = chart.dimensions.iter().map(|d| d.value).collect();
    let running = [0, 0, 1, 0, 0, 0, 0].map(Some);
    assert_eq!(states, running);

    // it never failed, which the counter says with a zero
    set(&rig, &[], &[("pool", 0)], &[]);
    rig.after(1).unwrap();
    let failure = "iis.application_pool_pool_time_since_failure";
    assert_eq!(rig.recorder.chart(failure).unwrap().updates, 1);
}

#[test]
fn workers_are_added_up_by_pool_and_a_new_worker_makes_no_spike() {
    let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
    let pools = [("a_pool", 3)];
    set(
        &rig,
        &[],
        &pools,
        &[("1_a_pool", 10), ("2_a_pool#1", 100), ("_Total", 110)],
    );
    rig.collect().unwrap();
    let served = |rig: &Rig| value(rig, "w3svc_w3wp_a_pool_requests_total", "requests");
    let threads = |rig: &Rig| value(rig, "iis_worker_a_pool_maximum_threads", "threads");
    assert_eq!(
        value(&rig, "w3svc_w3wp_a_pool_requests_active", "active"),
        Some(110)
    );
    assert_eq!((served(&rig), threads(&rig)), (Some(0), Some(100)));

    // the pool recycles: the old worker and its count are gone, the new one has served much already
    set(&rig, &[], &pools, &[("1_a_pool", 15), ("3_a_pool", 5000)]);
    rig.after(1).unwrap();
    assert_eq!(served(&rig), Some(5));
    set(&rig, &[], &pools, &[("1_a_pool", 15), ("3_a_pool", 5002)]);
    rig.after(1).unwrap();
    assert_eq!(served(&rig), Some(7));

    // it starts again
    set(&rig, &[], &pools, &[("1_a_pool", 15), ("3_a_pool", 1)]);
    rig.after(1).unwrap();
    assert_eq!(served(&rig), Some(7));
}

#[test]
fn what_is_removed_takes_its_charts_and_a_missing_object_only_after_a_while() {
    let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
    // without the role there is nothing
    rig.collect().unwrap();
    assert!(rig.recorder.live().is_empty());

    set(
        &rig,
        &[("one", 1), ("two", 1)],
        &[("pool", 3)],
        &[("7_pool", 1)],
    );
    // names are read again at most once a minute
    rig.after(60).unwrap();

    set(&rig, &[("one", 1)], &[], &[]);
    rig.after(1).unwrap();
    assert_eq!(rig.recorder.live().len(), 18 + 20);

    rig.setup.shared.machine.set([]);
    for _ in 1..Absence::READS {
        rig.after(1).unwrap();
        assert_eq!(rig.recorder.live().len(), 18 + 20);
    }
    rig.after(1).unwrap();
    assert!(rig.recorder.live().is_empty());

    // the role is installed again
    set(&rig, &[("one", 1)], &[], &[]);
    rig.after(60).unwrap();
    rig.after(1).unwrap();
    assert_eq!(rig.recorder.live().len(), 18 + 20);
}
