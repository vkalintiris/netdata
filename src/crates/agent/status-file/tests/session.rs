//! The life of the files, through the public API. Every location is a temporary directory.

use std::fs;
use std::path::Path;

use nd_status_file::*;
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
    }
}

/// No DMI, so that the machine of the test does not show.
fn identity(root: &Path) -> Identity {
    Identity {
        version: "v2".into(),
        install_type: "custom".into(),
        sentry_available: false,
        stack_traces: "libbacktrace".into(),
        boot_id: [7; 16],
        machine_id: [8; 16],
        hardware: HardwarePaths {
            sys: vec![root.join("sys")],
            dev: root.join("dev"),
            device_tree_model: root.join("model"),
        },
    }
}

fn start(root: &Path) -> Session {
    let host = HostId {
        id: [9; 16],
        since_ut: NOW,
    };
    Session::start(locations(root), identity(root), host)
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

fn crash(thread_name: &str) -> Crash<'_> {
    Crash {
        reason: ExitReason::SIGSEGV,
        signal: Some(SignalCode { signo: 11, code: 1 }),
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

    let record = writer.record(&crash("PLUGIN[12]")).unwrap();
    assert!(writer.record(&crash("other")).is_none());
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
    session.crash_writer().record(&oom).unwrap();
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
        thread_id: 5,
        thread_name: "MAIN",
        worker_job_id: 2,
        ..Fatal::default()
    });
    session.stack_trace("#0 first", "");
    let writer = session.crash_writer();
    writer.record(&crash("OTHER")).unwrap();
    let f = saved(root).fatal;
    assert_eq!((f.function.as_str(), f.thread.as_str()), ("first", "MAIN"));
    assert_eq!((f.thread_id, f.worker_job_id), (5, 2));
    assert_eq!(f.stack_trace, "#0 first");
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
    assert!(!session.post(&first, NOW, |_| false));
    assert!(report(&mut session, NOW).is_some());
    assert!(session.post(&first, NOW, |_| true));
    assert_eq!(saved(root).agent.posts, 1);
    assert!(report(&mut session, NOW + 22 * 3_600_000_000).is_none());
    assert!(report(&mut session, NOW + 24 * 3_600_000_000).is_some());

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
    let marker = dir.path().join("nologin");
    fs::write(&binary, "1").unwrap();
    let tracker = ExitTracker::new(Some(&binary), &[&marker]);
    fs::write(&binary, "22").unwrap();
    fs::write(&marker, "").unwrap();
    tracker.set(ExitReason::SIGTERM);
    assert_eq!(
        tracker.get(),
        ExitReason::SIGTERM | ExitReason::SYSTEM_SHUTDOWN | ExitReason::UPDATE
    );
    assert!(tracker.get().is_normal());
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
