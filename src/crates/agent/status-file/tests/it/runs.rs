// SPDX-License-Identifier: GPL-3.0-or-later
//! What a run of the daemon leaves in its file, and what the next one reads there.

use std::fs;

use nd_status_file::*;

use crate::support::{NOW, at, locations, saved, start};

#[test]
fn a_run_is_counted_and_read_by_the_next() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut first = start(root);
    assert_eq!(first.last().agent.status, DaemonStatus::None);
    first.startup_step(Some("startup(web)"), &at(NOW));
    assert_eq!(saved(root).fatal.function, "startup(web)");
    assert!(first.update(Some(DaemonStatus::Running), &at(NOW + 2_600_000)));
    assert_eq!(saved(root).agent.timings.init, 3);

    let second = start(root);
    assert_eq!(second.status().agent.restarts, 2);
    // the first run never exited, so it counts as a crash
    assert_eq!(second.status().agent.crashes, 1);
    assert_eq!(second.status().agent.reliability, -1);
    assert!(!second.was_incomplete_shutdown());
}

#[test]
fn shutdown_progress_refines_the_last_status() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut first = start(root);
    first.update(Some(DaemonStatus::Running), &at(NOW));
    first.shutdown_step(Some("web"), "info: timings 1", &at(NOW + 1));
    first.shutdown_step(Some("db"), "info: timings 2", &at(NOW + 2));
    // only the first exiting save goes to the synced file
    assert_eq!(saved(root).fatal.function, "shutdown(web)");
    assert!(root.join("lib").join(PROGRESS_FILENAME).exists());

    let second = start(root);
    assert_eq!(second.last().fatal.function, "shutdown(db)");
    assert_eq!(second.last().fatal.stack_trace, "info: timings 2");
    assert!(second.was_incomplete_shutdown());
    assert!(!root.join("lib").join(PROGRESS_FILENAME).exists());
}

#[test]
fn progress_alone_does_not_bring_a_run_back() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut first = start(root);
    first.shutdown_step(Some("web"), "", &at(NOW));
    first.shutdown_step(Some("db"), "", &at(NOW));
    fs::remove_file(root.join("lib").join(STATUS_FILENAME)).unwrap();
    assert_eq!(start(root).last().agent.status, DaemonStatus::None);
}

#[test]
fn fallbacks_take_over_and_are_cleared() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut session = start(root);
    // a directory in place of the file makes the primary location unusable
    let target = root.join("lib").join(STATUS_FILENAME);
    fs::create_dir(&target).unwrap();
    assert!(session.update(Some(DaemonStatus::Running), &at(NOW)));
    let copy = root.join("cache").join(STATUS_FILENAME);
    assert!(copy.is_file());
    assert_eq!(start(root).last().agent.status, DaemonStatus::Running);

    fs::remove_dir(&target).unwrap();
    assert!(session.update(None, &at(NOW)));
    assert!(target.is_file() && !copy.exists());
}

#[test]
fn a_fatal_error_is_recorded_once() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut session = start(root);
    let fatal = Fatal {
        filename: "web.c",
        function: "listen",
        message: "no port",
        thread_name: "WEB[2]",
        line: 7,
        ..Fatal::default()
    };
    assert!(session.fatal(&fatal));
    assert!(!session.fatal(&Fatal {
        message: "again",
        ..fatal
    }));
    assert!(saved(root).fatal.stack_trace.starts_with("info: will now"));
    session.stack_trace("#0 listen", "other");
    // steps of the shutdown that follows do not hide where it failed
    session.shutdown_step(Some("web"), "info: x", &at(NOW));
    let f = saved(root).fatal;
    assert_eq!(
        (f.function.as_str(), f.message.as_str()),
        ("listen", "no port")
    );
    assert_eq!(f.stack_trace, "#0 listen");
    assert_eq!(saved(root).agent.exit_reason, ExitReason::FATAL);
}

#[test]
fn the_shutdown_timeout_and_what_was_abandoned() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut session = start(root);
    for _ in 0..6 {
        session.shutdown_gave_up(&"s".repeat(400), "t");
    }
    session.shutdown_timeout("db", "info:  shutdown steps timings\n#1 x", Some("busy"));
    session.shutdown_step(Some("late"), "", &at(NOW));
    let status = saved(root);
    assert_eq!(status.fatal.function, "shutdown_timeout");
    assert_eq!(status.fatal.message, "shutdown timed out at step: db");
    assert_eq!(status.fatal.stack_trace, "shutdown timings:\n#1 x");
    assert_eq!(status.agent.shutdown.sqlite_unsafe, "busy");
    let abandoned = status.agent.shutdown.abandoned;
    assert!(abandoned.len() <= 639 && abandoned.ends_with("..."));
}

#[test]
fn an_update_keeps_the_reasons_of_the_session() {
    for timed_out in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut session = start(root);
        session.update(Some(DaemonStatus::Running), &at(NOW));
        let (reason, cause) = if timed_out {
            session.update(Some(DaemonStatus::Exiting), &at(NOW));
            session.shutdown_timeout("db", "", None);
            (ExitReason::SHUTDOWN_TIMEOUT, "exit timeout")
        } else {
            session.fatal(&Fatal::default());
            (ExitReason::FATAL, "killed fatal")
        };
        // the caller's reasons do not have the bit
        session.update(None, &at(NOW));
        assert_eq!(session.status().agent.exit_reason, reason);
        assert_eq!(start(root).check_last_exit().exit.cause, cause);
    }
}

#[test]
fn exit_reasons_detect_shutdown_and_update() {
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("netdata");
    fs::write(&binary, "1").unwrap();
    let tracker = ExitTracker::new(Some(&binary), || true);
    fs::write(&binary, "22").unwrap();
    tracker.set(ExitReason::SIGTERM);
    assert_eq!(
        tracker.get(),
        ExitReason::SIGTERM | ExitReason::SYSTEM_SHUTDOWN | ExitReason::UPDATE
    );
    assert!(tracker.get().is_normal());

    let tracker = ExitTracker::new(Some(&binary), || false);
    tracker.set(ExitReason::SIGTERM);
    assert_eq!(tracker.get(), ExitReason::SIGTERM);
}

#[test]
fn a_damaged_file_is_none_and_unknown_members_are_left_out() {
    assert!(Status::parse(b"").is_none());
    assert!(Status::parse(b"{}").is_none());
    assert!(Status::parse(b"{\"version\":30").is_none());
    let odd = b"{\"version\":30,\"agent\":{\"status\":\"later\",\"version\":null,\"new\":1},\"host\":{\"memory\":{}}}";
    let status = Status::parse(odd).unwrap();
    assert_eq!(status.agent.status, DaemonStatus::None);
    assert_eq!(status.host.memory.value, None);

    let dir = tempfile::tempdir().unwrap();
    let locations = locations(dir.path());
    let big = format!("{{\"version\":30}}{}", " ".repeat(70_000));
    fs::write(locations.primary.join(STATUS_FILENAME), big).unwrap();
    assert_eq!(start(dir.path()).last().version, 0);
}
