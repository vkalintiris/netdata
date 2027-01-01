//! The life of the files, through the public API. Every location is a temporary directory.

use std::fs;
use std::path::Path;

use nd_status_file::*;
use nd_sys::Hardware;
use serde_json::Value;

const RUNNING: &[u8] = include_bytes!("fixtures/c-running.json");
const NOW: u64 = 1_800_000_000_000_000;

fn locations(root: &Path) -> Locations {
    for dir in ["lib", "cache"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    Locations {
        primary: root.join("lib"),
        fallbacks: vec![root.join("cache")],
        user: 0,
    }
}

/// No DMI, so that the machine of the test does not show.
fn identity() -> Identity {
    Identity {
        version: "v2".into(),
        install_type: "custom".into(),
        sentry_available: false,
        stack_traces: "libbacktrace".into(),
        boot_id: [7; 16],
        machine_id: [8; 16],
        hardware: Hardware::unknown(),
    }
}

fn start(root: &Path) -> Session {
    let host = HostId {
        id: [9; 16],
        since_ut: NOW,
    };
    Session::start(locations(root), identity(), host)
}

fn at(now_ut: u64) -> Runtime<'static> {
    Runtime {
        now_ut,
        invocation: [3; 16],
        ..Runtime::default()
    }
}

fn saved(root: &Path) -> Status {
    Status::parse(&fs::read(root.join("lib").join(STATUS_FILENAME)).unwrap()).unwrap()
}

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

fn saved_record<'a>(writer: &'a CrashWriter, crash: &Crash<'a>) -> CrashRecord<'a> {
    match writer.record(crash) {
        Recorded::Saved(record) => record,
        _ => panic!("not saved"),
    }
}

#[cfg(unix)]
fn bad_address() -> SignalCode {
    SignalCode { signo: 11, code: 1 }
}

#[cfg(windows)]
fn bad_address() -> SignalCode {
    SignalCode::of_exception(0xC000_0005, false)
}

fn crash(thread_name: &str) -> Crash<'_> {
    Crash {
        reason: ExitReason::SIGSEGV,
        signal: Some(bad_address()),
        fault_address: 0xdead,
        thread_id: 77,
        thread_name,
        worker_job_id: 3,
        will_capture_stack_trace: true,
    }
}

#[test]
fn a_signal_handler_saves_the_crash() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut session = start(root);
    session.startup_step(Some("startup(db)"), &at(NOW));
    let writer = session.crash_writer();
    let before = saved(root);

    let first = crash("PLUGIN[12]");
    let record = saved_record(&writer, &first);
    // a signal inside the handler of the first thread does not wait for itself
    assert!(matches!(writer.record(&crash("other")), Recorded::Done));
    let status = saved(root);
    assert_eq!(status.agent.exit_reason, ExitReason::SIGSEGV);
    assert_eq!(status.fatal.thread, "PLUGIN");
    assert_eq!(status.fatal.function, "thread:PLUGIN:3");
    assert_eq!(status.fatal.signal_code, "SIGSEGV/SEGV_MAPERR");
    assert_eq!(status.fatal.fault_address, "0xDEAD");
    assert!(status.fatal.stack_trace.starts_with("info: will now"));
    // the rest is what was saved last
    assert_eq!(status.agent.restarts, before.agent.restarts);
    assert_eq!(status.host, before.host);
    assert_eq!(status.hw, before.hw);

    let trace = "#0 \"f\"\n#1 a\\b\t\u{1}é";
    record.stack_trace(trace, "crashed_here");
    let status = saved(root);
    assert_eq!(status.fatal.stack_trace, trace);
    assert_eq!(status.fatal.function, "crashed_here");

    // nothing may overwrite the record
    assert!(!session.update(None, &at(NOW)));
    assert_eq!(saved(root).fatal.stack_trace, trace);
}

#[test]
fn an_allocation_failure_is_saved_the_same_way() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let session = start(root);
    let oom = Crash {
        reason: ExitReason::OUT_OF_MEMORY,
        signal: None,
        fault_address: 0,
        will_capture_stack_trace: false,
        ..crash("MAIN")
    };
    drop(saved_record(&session.crash_writer(), &oom));
    let status = saved(root);
    assert_eq!(status.agent.exit_reason, ExitReason::OUT_OF_MEMORY);
    assert!(status.fatal.signal_code.is_empty() && status.fatal.fault_address.is_empty());
}

#[test]
fn a_signal_keeps_what_a_fatal_error_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut session = start(root);
    session.fatal(&Fatal {
        function: "first",
        message: "why \"it\" ended",
        thread_id: 5,
        thread_name: "MAIN",
        worker_job_id: 2,
        ..Fatal::default()
    });
    session.stack_trace("#0 first", "");
    let before = saved(root).fatal.message;
    let writer = session.crash_writer();
    drop(saved_record(&writer, &crash("OTHER")));
    let f = saved(root).fatal;
    assert_eq!((f.function.as_str(), f.thread.as_str()), ("first", "MAIN"));
    assert_eq!((f.thread_id, f.worker_job_id), (5, 2));
    assert_eq!(f.message, before);
    assert_eq!(f.stack_trace, "#0 first");
}

#[test]
fn a_second_crashing_thread_waits_for_the_first() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let writer = start(root).crash_writer();
    let second = Crash {
        thread_id: 78,
        ..crash("B")
    };
    let first = crash("A");
    let record = saved_record(&writer, &first);
    std::thread::scope(|scope| {
        let other = scope.spawn(|| matches!(writer.record(&second), Recorded::Done));
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!other.is_finished(), "it must not raise the signal yet");
        record.stack_trace("#0 a", "");
        drop(record);
        assert!(other.join().unwrap());
    });
}

#[test]
fn a_crash_that_cannot_be_saved_is_said_to_have_failed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let writer = start(root).crash_writer();
    for location in ["lib", "cache"] {
        fs::remove_dir(root.join(location)).unwrap();
    }
    assert!(matches!(writer.record(&crash("A")), Recorded::Failed));
    let second = Crash {
        thread_id: 78,
        ..crash("B")
    };
    assert!(matches!(writer.record(&second), Recorded::Failed));
}

#[cfg(unix)]
#[test]
fn a_fifo_in_place_of_the_temporary_file_does_not_block_the_crash() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let writer = start(root).crash_writer();
    let temp = root.join("lib").join(format!("{STATUS_FILENAME}-crash"));
    nix::unistd::mkfifo(&temp, nix::sys::stat::Mode::S_IRWXU).unwrap();
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let saved = matches!(writer.record(&crash("A")), Recorded::Saved(_));
        done.send(saved).unwrap();
    });
    let saved = finished.recv_timeout(std::time::Duration::from_secs(10));
    assert_eq!(saved, Ok(true));
    assert!(root.join("cache").join(STATUS_FILENAME).is_file());
}

#[test]
fn a_temporary_file_left_behind_is_reused() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let writer = start(root).crash_writer();
    let temp = root.join("lib").join(format!("{STATUS_FILENAME}-crash"));
    fs::write(&temp, "x".repeat(100_000)).unwrap();
    drop(saved_record(&writer, &crash("A")));
    assert_eq!(saved(root).agent.exit_reason, ExitReason::SIGSEGV);
}

#[test]
fn a_save_that_races_a_crash_does_not_replace_its_record() {
    for round in 0..100 {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut session = start(root);
        session.update(Some(DaemonStatus::Running), &at(NOW));
        let writer = session.crash_writer();
        std::thread::scope(|scope| {
            scope.spawn(|| while session.update(None, &at(NOW)) {});
            std::thread::sleep(std::time::Duration::from_micros(round * 97 % 5000));
            drop(saved_record(&writer, &crash("A")));
        });
        assert_eq!(
            saved(root).agent.exit_reason,
            ExitReason::SIGSEGV,
            "round {round}"
        );
    }
}

#[test]
fn an_event_is_posted_once_a_day() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let locations = locations(root);
    fs::write(locations.primary.join(STATUS_FILENAME), RUNNING).unwrap();
    let mut session = start(root);
    let last = session.check_last_exit();
    assert!(last.log.contains("Last exit status:") && last.log.contains("\"restarts\""));
    let report = |s: &mut Session, now| s.report(&last, ReportMode::All, false, 1, now);

    let first = report(&mut session, NOW).unwrap();
    // not delivered, so not marked
    assert!(report(&mut session, NOW).is_some());
    session.posted(&first, NOW);
    assert_eq!(saved(root).agent.posts, 1);
    assert!(report(&mut session, NOW + 22 * 3_600_000_000).is_none());
    assert!(report(&mut session, NOW + 24 * 3_600_000_000).is_some());
    // the clock went back: the time of the post is in the future
    assert!(report(&mut session, NOW - 3_600_000_000).is_some());

    // a test machine does not report its first run; off reports nothing
    assert!(
        session
            .report(&last, ReportMode::Off, false, 1, NOW)
            .is_none()
    );
    assert!(
        session
            .report(&last, ReportMode::All, true, 1, NOW)
            .is_none()
    );
}

#[test]
fn a_new_install_reports_this_run() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut session = start(root);
    let last = session.check_last_exit();
    // while the status cannot be saved, the report could repeat for ever
    for location in ["lib", "cache"] {
        fs::create_dir(root.join(location).join(STATUS_FILENAME)).unwrap();
    }
    assert!(
        session
            .report(&last, ReportMode::All, false, 1, NOW)
            .is_none()
    );
    for location in ["lib", "cache"] {
        fs::remove_dir(root.join(location).join(STATUS_FILENAME)).unwrap();
    }

    let report = session
        .report(&last, ReportMode::All, false, 1, NOW)
        .unwrap();
    let body: Value = serde_json::from_slice(&report.body).unwrap();
    assert_eq!(body["agent"]["status"], "none");
    assert_eq!(body["agent"]["version"], "v2");
}

#[test]
fn settings() {
    assert_eq!(ReportMode::parse("", true), ReportMode::All);
    assert_eq!(ReportMode::parse("", false), ReportMode::Off);
    assert_eq!(ReportMode::parse("crashes", false), ReportMode::Crashes);
    assert_eq!(ReportMode::parse("no", true), ReportMode::Off);
    let mut connected = Status::default();
    assert!(!default_reports_enabled(
        false,
        &connected,
        &Status::default()
    ));
    connected.agent.claim_id = Id([1; 16]);
    assert!(default_reports_enabled(
        false,
        &Status::default(),
        &connected
    ));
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
fn damaged_and_unknown_files() {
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
