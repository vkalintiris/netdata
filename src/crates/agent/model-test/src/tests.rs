// SPDX-License-Identifier: GPL-3.0-or-later
use std::{panic::catch_unwind, sync::Arc};

use nd_model::{ChartSpec, Collected, DimensionSpec, Hooks, Host, HostData, collect::Anomalies};
use serde_json::{Value, json};
use uuid::Uuid;

use super::*;

const NOW: i64 = 1_700_000_400;

#[test]
fn coarse_tiers_have_the_samples_of_the_finest() {
    let samples: Vec<Measured> = (1..=120)
        .map(|second| Measured {
            at: NOW + second,
            value: (second != 15).then_some(second as f64),
            is_anomalous: second == 3,
            is_reset: false,
        })
        .collect();
    let [all, tens, minutes] = tiers(1, &samples, [NOW + 110, NOW + 60]);
    assert_eq!(
        values(&*all, NOW + 14, NOW + 16),
        [
            (NOW + 14, Some(14.0)),
            (NOW + 15, None),
            (NOW + 16, Some(16.0))
        ]
    );
    let tens = points(&*tens, NOW, NOW + 120);
    assert_eq!(tens.len(), 11);
    assert_eq!((tens[0].sum, tens[0].max, tens[0].count), (55.0, 10.0, 10));
    assert_eq!((tens[0].anomaly_count, tens[1].count), (1, 9));
    assert_eq!(
        values(&*minutes, NOW, NOW + 120),
        [(NOW + 60, Some(1830.0 - 15.0))]
    );
}

#[test]
fn a_recorded_daemon_is_made_again() {
    let world = World::recorded(&json!({
        "now": NOW,
        "agent": {"guid": LOCAL, "hostname": "agent"},
        "hosts": [{
            "guid": "22222222-2222-2222-2222-222222222222", "hostname": "child",
            "charts": [{
                "id": "a.b", "name": "a.name", "context": "a.context", "update_every": 1, "priority": 7,
                "dimensions": [{"id": "x", "name": "y"}],
                "labels": [["key", "value"]],
                "first": NOW - 1, "rows": [[5], [null]],
            }],
        }],
    }));
    let names: Vec<_> = world.hosts.all().iter().map(hostname).collect();
    assert_eq!(names, ["agent", "child"]);
    let child = world.hosts.by_hostname("child").unwrap();
    let chart = child.chart_by_id("a.b").unwrap();
    let dimension = chart.dimension("x").unwrap();
    assert_eq!(
        values(&*dimension.metrics[0], NOW - 1, NOW),
        [(NOW - 1, Some(5.0)), (NOW, None)]
    );
    let data = nd_contexts::model::host_data(&child);
    assert_eq!((data.contexts, data.collected_metrics), (1, 1));
    assert!(data.retention.is_some());
}

fn hostname(host: &Arc<Host>) -> String {
    host.info().hostname.to_string()
}

/// As a test does that has more above the model.
#[test]
fn a_world_takes_hooks_of_the_test() {
    struct Mine(Contexts);
    impl Hooks for Mine {
        fn host_changed(&self, host: &Arc<Host>) {
            self.0.host_changed(host);
        }
        fn known_chart(&self, _: &Host, _: &str, _: &str) -> Option<Uuid> {
            Some(Uuid::from_u128(7))
        }
        fn host_data(&self, host: &Host) -> HostData {
            self.0.host_data(host)
        }
    }
    let world = World::with(NOW, |_, contexts| Arc::new(Mine(contexts)));
    let local = world
        .hosts
        .define_localhost(&host_spec(LOCAL, "here"), NOW)
        .unwrap();
    let chart = local.define_chart(&a_chart(), NOW).unwrap();
    assert_eq!(chart.uuid, Uuid::from_u128(7));
}

fn a_chart() -> ChartSpec<'static> {
    ChartSpec {
        type_id: "a",
        id: "b",
        update_every: 1,
        ..Default::default()
    }
}

#[test]
fn a_host_alone_keeps_samples() {
    let (_hosts, host) = localhost(NOW);
    let chart = host.define_chart(&a_chart(), NOW).unwrap();
    let spec = DimensionSpec {
        id: "d",
        ..DimensionSpec::default()
    };
    let dimension = chart.define_dimension(&spec, NOW).unwrap();
    let mut row = chart
        .begin_points(clock(NOW), 1, NOW, NOW, Anomalies::Here)
        .unwrap();
    row.store(
        &dimension,
        Collected::Integer(1),
        0.1,
        nd_base::SnFlags::DEFAULT,
    )
    .unwrap();
    row.finish();
    assert_eq!(values(&*dimension.metrics[0], NOW, NOW), [(NOW, Some(0.1))]);
}

fn nothing_known(_: &str, _: &Value, _: &Value) -> bool {
    false
}

#[test]
fn differences_have_their_path() {
    let c = json!({"a": [1, {"b": 2}], "gone": null, "list": [1], "same": 1});
    let ours = json!({"a": [1, {"b": 3}], "new": 4, "list": [], "same": 1.0});
    assert_eq!(
        differences(&c, &ours, nothing_known),
        [
            "/a/1/b: C 2, ours 3",
            "/gone: C null, ours has none",
            "/list: C has 1, we have 0",
            "/new: C has none, ours 4"
        ]
    );
    let known = |path: &str, _: &Value, _: &Value| path.starts_with("/a/1") || path == "/new";
    assert_eq!(differences(&c, &ours, known).len(), 2);
}

#[test]
fn recorded_cases_fail_together_or_for_want_of_any() {
    let failure = |cases: Cases| {
        let panic = catch_unwind(|| cases.end()).unwrap_err();
        panic.downcast_ref::<String>().cloned().unwrap_or_default()
    };
    let mut cases = Cases::default();
    cases.add("good", Vec::new());
    cases.add("bad", vec!["/a: C 1, ours 2".into()]);
    assert_eq!(
        failure(cases),
        "1 of 2 cases differ:\nbad (1):\n  /a: C 1, ours 2"
    );
    assert!(catch_unwind(|| Cases::default().end()).is_err());
}
