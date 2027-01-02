// SPDX-License-Identifier: GPL-3.0-or-later
//! The thread that writes: its queue, its order and its end.

use crate::maintenance::Slow;
use nd_test::LIMIT;
use std::{
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use nd_metadata::{
    DimensionData, DimensionRetention, Limits, Maintenance, RejectReason, Write, Writer,
    WriterOptions,
};
use uuid::Uuid;

use crate::support::{
    CHILD, Daemon, Engine, empty, label, queued, stored_chart, stored_dimension, stored_host,
};

fn writer(daemon: &Daemon, capacity: usize) -> Writer {
    let options = WriterOptions {
        capacity,
        data: Arc::new(Engine::default()),
        maintenance: Some(Maintenance::new(Limits::default(), Instant::now())),
    };
    Writer::start(Arc::clone(&daemon.store), options).unwrap()
}

/// Waits until the writing thread has taken all that waits.
fn under_way(writer: &Writer) {
    nd_test::wait_until("the writer to take the batch", || writer.waiting() == 0);
}

#[test]
fn the_writer_stores_what_waits_and_refuses_what_does_not_fit() {
    let daemon = empty();
    let writer = writer(&daemon, 2);
    let (tell, told) = mpsc::channel();
    let submit = |batch: Vec<Write>| {
        let tell = tell.clone();
        writer.submit(batch, move |result| tell.send(result.is_ok()).unwrap())
    };

    // the writer of the database is taken: nothing is stored, and no caller waits
    let held = daemon.meta.lock().unwrap();
    submit(vec![stored_chart(1, CHILD)]).unwrap();
    under_way(&writer);
    submit(vec![stored_chart(2, CHILD), stored_chart(3, CHILD)]).unwrap();
    let rejected = submit(vec![stored_chart(4, CHILD)]).unwrap_err();
    assert_eq!(rejected.reason, RejectReason::Full);
    assert_eq!(rejected.batch, [stored_chart(4, CHILD)]);
    drop(held);

    let ended = writer.shutdown(LIMIT);
    assert!(ended.finished && ended.dropped == 0);
    assert_eq!(told.try_iter().collect::<Vec<_>>(), [true, true]);
    assert_eq!(daemon.count("SELECT count(*) FROM chart"), 3);
    let rejected = submit(vec![]).unwrap_err();
    assert_eq!(rejected.reason, RejectReason::Closed);
}

#[test]
fn shutdown_gives_up_at_its_deadline() {
    let daemon = empty();
    let writer = writer(&daemon, 10);
    let (tell, told) = mpsc::channel();
    let held = daemon.meta.lock().unwrap();
    for id in [1, 2] {
        // the second batch is queued once the first is under way
        under_way(&writer);
        let tell = tell.clone();
        writer
            .submit(vec![stored_chart(id, CHILD)], move |result| {
                tell.send(result.map_err(|failed| (failed.batch.len(), failed.error.to_string())))
                    .unwrap()
            })
            .unwrap();
    }
    let ended = writer.shutdown(Duration::from_millis(50));
    assert!(!ended.finished);
    drop(held);
    // the batch that was under way is stored, the other one is given back
    assert_eq!(told.recv().unwrap(), Ok(()));
    assert_eq!(
        told.recv().unwrap(),
        Err((1, "the daemon is stopping".to_string()))
    );
    daemon.meta.close(Duration::from_secs(1));
    daemon.context.close(Duration::from_secs(1));
}

#[test]
fn a_shutdown_does_not_wait_for_the_clean_up() {
    let daemon = queued(100);
    let (asked, asks) = mpsc::channel();
    let limits = Limits {
        pass_every: Duration::from_millis(1),
        context_first_after: Duration::ZERO,
        first_check_after: Duration::from_secs(1000),
        rows_per_step: 1,
        // the walk over all dimensions takes ten seconds, and one pass would have time for it
        slice: LIMIT,
        ..Limits::default()
    };
    let options = WriterOptions {
        capacity: 10,
        data: Arc::new(Slow {
            per_dimension: Duration::from_millis(100),
            asked,
        }),
        maintenance: Some(Maintenance::new(limits, Instant::now())),
    };
    let writer = Writer::start(Arc::clone(&daemon.store), options).unwrap();
    asks.recv().unwrap();
    let (tell, told) = mpsc::channel();
    writer
        .submit(vec![stored_chart(2, CHILD)], move |result| {
            tell.send(result.is_ok()).unwrap()
        })
        .unwrap();
    let ended = writer.shutdown(LIMIT);
    assert!(ended.finished && ended.dropped == 0, "{ended:?}");
    assert_eq!(told.recv(), Ok(true));
    assert!(
        daemon.count("SELECT count(*) FROM dimension") > 0,
        "the clean-up went on to its end"
    );
}

struct Broken;

impl DimensionData for Broken {
    fn retention(&self, _: Uuid) -> DimensionRetention {
        panic!("broken engine")
    }
}

#[test]
fn a_panic_does_not_end_the_writer() {
    let daemon = empty();
    let options = WriterOptions {
        capacity: 10,
        data: Arc::new(Broken),
        maintenance: None,
    };
    let writer = Writer::start(Arc::clone(&daemon.store), options).unwrap();
    writer
        .submit(vec![], |_| panic!("broken callback"))
        .unwrap();
    let (tell, told) = mpsc::channel();
    let delete = vec![
        stored_chart(1, CHILD),
        Write::DeleteDimension(Uuid::from_u128(10)),
    ];
    for batch in [delete, vec![stored_chart(2, CHILD)]] {
        let tell = tell.clone();
        writer
            .submit(batch, move |result| {
                let failed = result.map_err(|f| (f.batch.len(), f.error.to_string()));
                tell.send(failed).unwrap()
            })
            .unwrap();
    }
    assert_eq!(
        told.recv_timeout(LIMIT).unwrap(),
        Err((2, "storing the batch panicked".to_string()))
    );
    assert_eq!(told.recv_timeout(LIMIT).unwrap(), Ok(()));
    let ended = writer.shutdown(LIMIT);
    assert!(ended.finished && ended.dropped == 0);
    assert_eq!(daemon.count("SELECT count(*) FROM chart"), 1);
}

/// `dimensions` rows of new charts, each with ten of them.
fn new_charts(dimensions: u128) -> Vec<Write> {
    let of = |id: u128| {
        let chart = 1_000_000 + id / 10;
        let row = id.is_multiple_of(10).then(|| stored_chart(chart, CHILD));
        row.into_iter().chain([stored_dimension(id + 1, chart)])
    };
    (0..dimensions).flat_map(of).collect()
}

#[test]
fn a_large_batch_lets_others_have_the_database() {
    let daemon = empty();
    let writer = writer(&daemon, 1 << 20);
    // it has to take much longer than one turn, also on a fast machine: an M2 stores 100 000 of them in one
    const DIMENSIONS: u32 = 400_000;
    let batch = new_charts(DIMENSIONS.into());
    let changes = batch.len() as u64;
    writer.submit(batch, |_| ()).unwrap();
    nd_test::wait_until("the first change of the batch", || writer.made() > 0);
    // as health does for an event
    daemon
        .meta
        .lock()
        .unwrap()
        .execute_batch("INSERT INTO health_log (health_log_id) VALUES (1)")
        .unwrap();
    assert!(writer.made() < changes, "it waited for the whole batch");
    let ended = writer.shutdown(LIMIT);
    assert!(ended.finished && ended.dropped == 0);
    let stored = daemon.count("SELECT count(*) FROM dimension");
    assert_eq!(stored, DIMENSIONS.into());
    assert_eq!(daemon.count("SELECT count(*) FROM health_log"), 1);
}

#[test]
fn the_rows_of_new_dimensions_overtake_what_describes_them() {
    let daemon = empty();
    let writer = writer(&daemon, 1000);
    let (tell, told) = mpsc::channel();
    let submit = |name: &'static str, batch: Vec<Write>| {
        let tell = tell.clone();
        writer
            .submit(batch, move |_| tell.send(name).unwrap())
            .unwrap();
    };
    let held = daemon.meta.lock().unwrap();
    submit("under way", vec![stored_chart(1, CHILD)]);
    under_way(&writer);
    let labels = Write::ChartLabels {
        chart: Uuid::from_u128(2),
        labels: vec![label("a", "1")],
    };
    submit("labels", vec![labels]);
    submit("rows", vec![stored_chart(2, CHILD), stored_dimension(3, 2)]);
    submit("deletion", vec![Write::DeleteDimension(Uuid::from_u128(4))]);
    assert_eq!((writer.waiting(), writer.waiting_first()), (4, 3));
    drop(held);
    let ended = writer.shutdown(LIMIT);
    assert!(ended.finished && ended.dropped == 0);
    let order: Vec<_> = told.try_iter().collect();
    assert_eq!(order, ["under way", "rows", "deletion", "labels"]);
}

#[test]
fn a_node_that_cloud_forgot_does_not_get_its_id_back_from_the_queue() {
    let daemon = empty();
    daemon.apply(&[stored_host(CHILD, 1)]);
    let writer = writer(&daemon, 1000);
    let held = daemon.meta.lock().unwrap();
    writer.submit(vec![stored_chart(1, CHILD)], |_| ()).unwrap();
    under_way(&writer);
    let node_id = Write::NodeId {
        host: CHILD,
        node_id: Some(Uuid::from_u128(5)),
    };
    writer.submit(vec![node_id], |_| ()).unwrap();
    writer
        .submit(vec![Write::UnregisterNode(CHILD)], |_| ())
        .unwrap();
    drop(held);
    let ended = writer.shutdown(LIMIT);
    assert!(ended.finished && ended.dropped == 0);
    assert_eq!(
        daemon.count("SELECT count(*) FROM node_instance WHERE node_id IS NOT NULL"),
        0
    );
}

#[test]
fn what_describes_a_host_goes_before_the_charts_that_wait() {
    let daemon = empty();
    let writer = writer(&daemon, 1000);
    let (tell, told) = mpsc::channel();
    let submit = |name: &'static str, batch: Vec<Write>| {
        let tell = tell.clone();
        writer
            .submit(batch, move |_| tell.send(name).unwrap())
            .unwrap();
    };
    let held = daemon.meta.lock().unwrap();
    submit("under way", vec![stored_chart(1, CHILD)]);
    under_way(&writer);
    submit("charts", vec![stored_chart(2, CHILD)]);
    submit("forgotten", vec![Write::UnregisterNode(CHILD)]);
    submit("more charts", vec![stored_chart(3, CHILD)]);
    let labels = Write::HostLabels {
        host: CHILD,
        labels: vec![label("a", "1")],
    };
    submit("host", vec![stored_host(CHILD, 1), labels]);
    drop(held);
    let ended = writer.shutdown(LIMIT);
    assert!(ended.finished && ended.dropped == 0);
    let order: Vec<_> = told.try_iter().collect();
    // not before what changes the same rows
    assert_eq!(
        order,
        ["under way", "charts", "forgotten", "host", "more charts"]
    );
}

#[test]
fn no_commit_of_a_stop_copies_the_log() {
    let daemon = empty();
    let writer = writer(&daemon, 1000);
    let pages = || -> i64 {
        let db = daemon.meta.lock().unwrap();
        db.query_first("PRAGMA wal_autocheckpoint", [], |row| row.get(0).unwrap())
            .unwrap()
            .unwrap()
    };
    assert_ne!(pages(), 0);
    let held = daemon.meta.lock().unwrap();
    writer.submit(vec![stored_chart(1, CHILD)], |_| ()).unwrap();
    under_way(&writer);
    writer.submit(vec![stored_chart(2, CHILD)], |_| ()).unwrap();
    std::thread::scope(|scope| {
        let stop = scope.spawn(|| writer.shutdown(LIMIT));
        // the stop is known to the writer before it takes the next batch
        nd_test::wait_until("the writer to refuse batches", || {
            writer.submit(vec![], |_| ()).is_err()
        });
        drop(held);
        assert!(stop.join().unwrap().finished);
    });
    assert_eq!(pages(), 0);
}

/// An engine whose answers take as long as a slow disk.
struct Unhurried(Duration);

impl DimensionData for Unhurried {
    fn retention(&self, _: Uuid) -> DimensionRetention {
        std::thread::sleep(self.0);
        DimensionRetention::Stored
    }
}

#[test]
fn a_shutdown_waits_while_changes_are_made() {
    let slow = |changes: u128| -> Vec<Write> {
        (0..changes)
            .map(|id| Write::DeleteDimension(Uuid::from_u128(id)))
            .collect()
    };
    let start = |daemon: &Daemon| {
        let options = WriterOptions {
            capacity: 1000,
            data: Arc::new(Unhurried(Duration::from_millis(20))),
            maintenance: None,
        };
        Writer::start(Arc::clone(&daemon.store), options).unwrap()
    };
    let daemon = empty();
    let writer = start(&daemon);
    writer.submit(slow(100), |_| ()).unwrap();
    // all of it takes two seconds, one change far less than the patience
    let ended = writer.shutdown_while_writing(Duration::from_secs(1), LIMIT);
    assert!(ended.finished && ended.dropped == 0, "{ended:?}");

    // the limit counts all the same, and what was made until then stays
    let daemon = empty();
    let writer = start(&daemon);
    let mut batch = vec![stored_chart(1, CHILD), stored_dimension(2, 1)];
    batch.extend(slow(500));
    let (tell, told) = mpsc::channel();
    writer
        .submit(batch, move |result| tell.send(result.is_ok()).unwrap())
        .unwrap();
    let limit = Duration::from_millis(500);
    let ended = writer.shutdown_while_writing(LIMIT, limit);
    assert!(!ended.finished || ended.dropped > 0, "{ended:?}");
    assert!(!told.recv().unwrap());
    assert_eq!(daemon.count("SELECT count(*) FROM dimension"), 1);
}
