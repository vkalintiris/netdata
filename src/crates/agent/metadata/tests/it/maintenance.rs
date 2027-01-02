// SPDX-License-Identifier: GPL-3.0-or-later
//! The clean-up.

use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

use nd_metadata::{DimensionData, DimensionRetention, Limits, Maintenance, Write};
use uuid::Uuid;

use crate::support::{
    CHILD, Engine, PARENT, chart, empty, label, limits, queued, stored_chart, stored_dimension,
    stored_host,
};

#[test]
fn what_has_no_data_or_no_owner_is_removed_when_due() {
    let daemon = empty();
    let mut batch = vec![stored_host(CHILD, 1), stored_chart(1, CHILD)];
    batch.extend((10..15).map(|id| stored_dimension(id, 1)));
    // a chart without dimensions, labels without a chart, and alert rows of a host that is gone
    batch.push(stored_chart(2, CHILD));
    batch.push(Write::ChartLabels {
        chart: Uuid::from_u128(3),
        labels: vec![label("a", "1")],
    });
    daemon.apply(&batch);
    daemon
        .meta
        .lock()
        .unwrap()
        .execute_batch(
            "INSERT INTO health_log (health_log_id, host_id, alarm_id) VALUES (1, x'00', 1); \
             INSERT INTO health_log_detail (health_log_id) VALUES (1); \
             INSERT INTO alert_version (health_log_id) VALUES (1); \
             INSERT INTO alert_queue (host_id) VALUES (x'00')",
        )
        .unwrap();
    let engine = Engine::default();
    engine
        .gone
        .lock()
        .unwrap()
        .extend([10, 11, 13].map(Uuid::from_u128));

    let start = Instant::now();
    let mut maintenance = Maintenance::new(limits(), start);
    maintenance
        .run(&daemon.store, &engine, start, &|| false)
        .unwrap();
    assert_eq!(daemon.count("SELECT count(*) FROM dimension"), 5);

    // the dimensions first; the charts and labels in the passes in which the check before them rests
    let due = start + Duration::from_secs(11);
    maintenance
        .run(&daemon.store, &engine, due, &|| false)
        .unwrap();
    assert_eq!(daemon.count("SELECT count(*) FROM dimension"), 2);
    assert_eq!(daemon.count("SELECT count(*) FROM chart"), 2);
    for table in [
        "health_log",
        "health_log_detail",
        "alert_version",
        "alert_queue",
    ] {
        assert_eq!(daemon.count(&format!("SELECT count(*) FROM {table}")), 0);
    }
    maintenance
        .run(&daemon.store, &engine, due, &|| false)
        .unwrap();
    assert_eq!(daemon.count("SELECT count(*) FROM chart"), 1);
    assert_eq!(daemon.count("SELECT count(*) FROM chart_label"), 1);
    maintenance
        .run(&daemon.store, &engine, due, &|| false)
        .unwrap();
    assert_eq!(daemon.count("SELECT count(*) FROM chart_label"), 0);
}

#[test]
fn queued_contexts_are_cleaned_up_host_by_host() {
    let daemon = empty();
    let mut other = chart(2, PARENT);
    other.context = "disk.ops".into();
    daemon.apply(&[
        stored_chart(1, CHILD),
        stored_dimension(10, 1),
        stored_dimension(11, 1),
        Write::Chart(Box::new(other)),
        stored_dimension(20, 2),
        Write::ScheduleContextCleanup {
            host: CHILD,
            context: "disk.io".into(),
        },
        Write::ScheduleContextCleanup {
            host: PARENT,
            context: "disk.io".into(),
        },
    ]);
    let engine = Engine::default();
    engine
        .gone
        .lock()
        .unwrap()
        .extend([10, 20].map(Uuid::from_u128));
    let start = Instant::now();
    // the check of all dimensions is not due
    let limits = Limits {
        first_check_after: Duration::from_secs(1000),
        ..limits()
    };
    let mut maintenance = Maintenance::new(limits, start);
    for _ in 0..3 {
        maintenance
            .run(
                &daemon.store,
                &engine,
                start + Duration::from_secs(10),
                &|| false,
            )
            .unwrap();
    }
    // 20 has no data, but its context was not queued for its host
    assert_eq!(daemon.count("SELECT count(*) FROM dimension"), 2);
    assert_eq!(daemon.count("SELECT count(*) FROM ctx_metadata_cleanup"), 0);
}

#[test]
fn without_an_engine_the_clean_up_of_contexts_removes_nothing() {
    let daemon = queued(1);
    let engine = Engine {
        none_at_all: true,
        ..Engine::default()
    };
    let start = Instant::now();
    let mut maintenance = Maintenance::new(limits(), start);
    let due = start + Duration::from_secs(10);
    maintenance
        .run(&daemon.store, &engine, due, &|| false)
        .unwrap();
    assert_eq!(daemon.count("SELECT count(*) FROM dimension"), 1);
    // as in C, the context leaves the queue
    assert_eq!(daemon.count("SELECT count(*) FROM ctx_metadata_cleanup"), 0);
}

/// An engine that takes its time, and says that nothing has data.
pub(crate) struct Slow {
    pub(crate) per_dimension: Duration,
    pub(crate) asked: mpsc::Sender<()>,
}

impl DimensionData for Slow {
    fn retention(&self, _: Uuid) -> DimensionRetention {
        let _ = self.asked.send(());
        std::thread::sleep(self.per_dimension);
        DimensionRetention::Gone
    }
}

#[test]
fn the_clean_up_of_contexts_keeps_to_its_slice_and_to_stop() {
    let daemon = queued(3);
    let (asked, _asks) = mpsc::channel();
    let engine = Slow {
        per_dimension: Duration::from_millis(250),
        asked,
    };
    let start = Instant::now();
    let limits = Limits {
        first_check_after: Duration::from_secs(1000),
        slice: Duration::from_millis(200),
        rows_per_step: 1,
        ..limits()
    };
    let mut maintenance = Maintenance::new(limits, start);
    let due = start + Duration::from_secs(10);
    let mut pass = |stop: bool| {
        maintenance
            .run(&daemon.store, &engine, due, &|| stop)
            .unwrap();
        daemon.count("SELECT count(*) FROM dimension")
    };

    assert_eq!(pass(true), 3);
    // one chunk fills the slice
    assert_eq!(pass(false), 2);
    assert_eq!(daemon.count("SELECT count(*) FROM ctx_metadata_cleanup"), 1);
    // queued while the walk is under way: it stays for the next round
    daemon.apply(&[Write::ScheduleContextCleanup {
        host: CHILD,
        context: "disk.ops".into(),
    }]);
    // the walk goes on where it stopped
    assert_eq!(pass(false), 1);
    assert_eq!(pass(false), 0);
    assert_eq!(daemon.count("SELECT count(*) FROM ctx_metadata_cleanup"), 1);
}
