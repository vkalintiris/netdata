// SPDX-License-Identifier: GPL-3.0-or-later
//! Web requests, queries, network traffic and the answers of Cloud.

use super::*;

#[test]
fn web_figures_stay_between_requests() {
    let mut daemon = daemon(true);
    let counters = daemon.pulse.counters().clone();
    daemon.collect(0, &figures(), None);
    assert_eq!(daemon.value("netdata.response_time", "average"), 0);
    // nothing was compressed yet
    assert_eq!(daemon.recorder.chart("netdata.compression_ratio"), None);

    counters.client_connected();
    counters.client_connected();
    counters.client_disconnected();
    counters.request_completed(Duration::from_micros(1000), 100, 25);
    counters.request_completed(Duration::from_micros(3000), 100, 25);
    daemon.collect(1, &figures(), None);
    assert_eq!(daemon.value("netdata.clients", "clients"), 1);
    assert_eq!(daemon.value("netdata.requests", "requests"), 2);
    assert_eq!(daemon.value("netdata.response_time", "average"), 2000);
    assert_eq!(daemon.value("netdata.response_time", "max"), 3000);
    assert_eq!(daemon.value("netdata.compression_ratio", "savings"), 75_000);

    daemon.collect(2, &figures(), None);
    assert_eq!(daemon.value("netdata.response_time", "average"), 2000);
    assert_eq!(daemon.value("netdata.response_time", "max"), 2000);
}

#[test]
fn queries_and_traffic_are_counted_by_source() {
    let mut daemon = daemon(false);
    let counters = daemon.pulse.counters().clone();
    daemon.collect(0, &Figures::default(), None);
    assert_eq!(daemon.recorder.chart("netdata.db_points_results"), None);
    assert_eq!(daemon.recorder.chart("netdata.network_api"), None);
    assert_eq!(daemon.recorder.chart("netdata.aclk_mqtt_inflight"), None);

    counters.queries(QuerySource::Data, 2, 100, 20);
    counters.queries(QuerySource::Health, 1, 0, 0);
    counters.web_bytes(3, 4);
    daemon.collect(1, &figures(), None);
    assert_eq!(daemon.value("netdata.queries", "/api/vX/data"), 2);
    assert_eq!(daemon.value("netdata.queries", "health"), 6);
    assert_eq!(daemon.value("netdata.queries", "replication"), 2);
    assert_eq!(daemon.value("netdata.db_samples_read", "replication"), 30);
    assert_eq!(daemon.value("netdata.db_points_results", "replication"), 10);
    assert_eq!(daemon.value("netdata.db_samples_read", "/api/vX/data"), 100);
    assert_eq!(
        daemon.value("netdata.db_points_results", "/api/vX/data"),
        20
    );
    let api = daemon.chart("netdata.network_api");
    assert_eq!((api.value("in"), api.value("out")), (Some(3), Some(4)));
    assert_eq!(daemon.value("netdata.network_statsd", "in"), 10);
}

#[test]
fn a_look_at_durations_begins_new_ones() {
    let counters = Counters::default();
    for ms in [3, 1, 2] {
        counters.cloud_acknowledged(Duration::from_millis(ms));
    }
    let taken = counters.acks.take();
    assert_eq!((taken.min, taken.average, taken.max), (1000, 2000, 3000));
    assert_eq!(counters.acks.take(), Default::default());
}
