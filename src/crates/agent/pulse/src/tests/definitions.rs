// SPDX-License-Identifier: GPL-3.0-or-later
//! Which charts there are, and how they are described: as a C daemon describes them.

use std::{collections::HashMap, time::Duration};

use nd_base::ChartType;
use nd_collect::{Cx, Instance, Recorded, Tick};

use super::*;

/// What a C daemon answered in `/api/v1/charts`, a parent and a child of it, with `[pulse] extended = yes`, of the charts
/// that are made here. `netdata.streaming_info_failed_outbound` is not: streaming does not count those requests.
const C_CHARTS: &str = include_str!("../../tests/fixtures/charts-c.tsv");

fn kind(chart: &Recorded) -> &'static str {
    match chart.kind {
        ChartType::Line => "line",
        ChartType::Area => "area",
        ChartType::Stacked => "stacked",
        _ => "other",
    }
}

#[test]
fn charts_are_those_of_c() {
    let mut daemon = daemon(true);
    attach(&daemon.hosts);
    let counters = daemon.pulse.counters().clone();
    counters.web_bytes(10, 10);
    counters.request_completed(Duration::from_millis(2), 100, 40);
    counters.queries(QuerySource::Data, 1, 10, 5);
    daemon.collect(0, &figures(), Some(&running()));

    let tables = table::Tables::new();
    let sample = storage::Retention { space: 1, time: 2 };
    let retention = tables.stats(&storage::RETENTION);
    for tier in ["0", "1", "2"] {
        let instance = Instance::new(tier).label("tier", tier);
        retention.charts(instance).update(
            &Cx {
                tick: Tick {
                    update_every: 1,
                    ..cx(&daemon.recorder, 0).tick
                },
                sink: &*daemon.recorder,
            },
            &sample,
        );
    }

    let mine: HashMap<String, Recorded> = daemon
        .recorder
        .charts()
        .into_iter()
        .map(|(id, chart)| (id.replace(CHILD, "GUID"), chart))
        .collect();
    let mut compared = 0;
    for line in C_CHARTS.lines() {
        let c: Vec<&str> = line.split('\t').collect();
        let [
            id,
            context,
            family,
            title,
            units,
            priority,
            chart_type,
            plugin,
            module,
            every,
            dims,
            labels,
        ] = c[..]
        else {
            panic!("bad line {line}");
        };
        let chart = mine.get(id).unwrap_or_else(|| panic!("no chart {id}"));
        let described = (
            chart.context.as_str(),
            chart.family.as_str(),
            chart.title.as_str(),
            chart.units.as_str(),
            chart.priority.to_string(),
            kind(chart),
            chart.plugin.as_str(),
            chart.module.as_str(),
            chart.update_every.to_string(),
        );
        let expected = (
            context,
            family,
            title,
            units,
            priority.to_owned(),
            chart_type,
            plugin,
            module,
            every.to_owned(),
        );
        assert_eq!(described, expected, "{id}");
        let ids: Vec<&str> = chart.dimensions.iter().map(|d| d.id.as_str()).collect();
        match id {
            // C splits memory by its allocators
            "netdata.memory" => assert!(ids.contains(&"dbengine") && ids.contains(&"other")),
            // the recorder has only the tier of localhost
            "netdata.db_samples_collected" => assert_eq!(ids, ["tier0"]),
            _ => assert_eq!(ids.join(";"), dims, "{id}"),
        }
        for label in labels.split(';').filter(|l| !l.is_empty()) {
            let (name, value) = label.split_once('=').unwrap();
            assert_eq!(chart.label(name), Some(value), "{id}");
        }
        compared += 1;
    }
    assert_eq!(compared, C_CHARTS.lines().count());
}

#[test]
fn only_extended_charts_are_left_out_without_it() {
    let mut daemon = daemon(false);
    daemon.collect(0, &figures(), Some(&running()));
    let live = daemon.recorder.live();
    for id in [
        "netdata.compression_ratio",
        "netdata.sqlite3_queries",
        "netdata.heartbeat",
        "netdata.ml_memory_used",
        "netdata.dbengine_memory",
        "netdata.network_aclk_messages",
        "netdata.streaming_rejections_inbound",
    ] {
        assert!(!live.iter().any(|l| l == id), "{id}");
    }
    for id in [
        "netdata.server_cpu",
        "netdata.dbengine_global_errors",
        "netdata.aclk_mqtt_inflight",
        "netdata.aclk_puback_latency_stats",
        "netdata.netdata.streaming_inbound_permanent",
        "netdata.thread_cpu_main",
        "netdata.task_failures",
    ] {
        assert!(live.iter().any(|l| l == id), "{id} in {live:?}");
    }
}
