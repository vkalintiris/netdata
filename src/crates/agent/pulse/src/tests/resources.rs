// SPDX-License-Identifier: GPL-3.0-or-later
//! Memory, descriptors, queues, the disk and the room that is left on it.

use super::*;

#[test]
fn the_process_tells_its_memory_threads_files_and_queues() {
    let mut daemon = daemon(false);
    let mut figures = figures();
    figures.dbengine.as_mut().unwrap().engine.hot_bytes = 24_000;
    daemon.collect(0, &figures, None);
    let memory = daemon.chart("netdata.memory");
    assert_eq!(memory.value("dbengine"), Some(24_000));
    assert_eq!(memory.value("other"), Some(1000 * 1024 - 25_000));
    assert_eq!(memory.value("sqlite3"), None);
    assert_eq!(
        daemon.value("netdata.process_memory", "anonymous"),
        600 * 1024
    );
    assert_eq!(daemon.value("netdata.process_threads", "threads"), 3);
    assert_eq!(daemon.value("netdata.process_file_descriptors", "open"), 1);
    assert_eq!(daemon.value("netdata.queue_depth_ml", "items"), 3);
    assert_eq!(daemon.recorder.chart("netdata.queue_drops_ml"), None);
    let busy = daemon.chart("netdata.runtime_busy_main");
    assert_eq!(busy.dimension("busy").unwrap().divisor, 40_000);
    assert_eq!(busy.label("runtime"), Some("main"));
}

#[test]
fn waits_for_a_slow_disk_are_shown() {
    let mut daemon = daemon(false);
    let mut figures = figures();
    let tier = nd_dbengine::engine::IoStatistics {
        collection_waits: 3,
        ..Default::default()
    };
    if let Some(dbengine) = &mut figures.dbengine {
        dbengine.engine.tiers = vec![tier, tier];
    }
    daemon.collect(0, &figures, None);
    assert_eq!(
        daemon.value("netdata.dbengine_collection_waits", "waited"),
        6
    );
}

#[test]
fn retention_is_a_share_of_the_limits() {
    let tier = nd_storage::TierStatistics {
        disk_used: 25,
        disk_free: 75,
        first_time: Some(900),
        max_retention: Some(50),
        ..Default::default()
    };
    let kept = storage::Retention::of(&tier, 1000);
    assert_eq!((kept.space, kept.time), (25, 100));
    let limited = storage::Retention::of(
        &nd_storage::TierStatistics {
            disk_max: 50,
            max_retention: None,
            ..tier
        },
        1000,
    );
    assert_eq!((limited.space, limited.time), (50, 0));
}
