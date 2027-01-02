// SPDX-License-Identifier: GPL-3.0-or-later
//! What a thread that crashes saves, and who else may write at that time.

use std::fs;
use std::time::Duration;

use nd_status_file::*;

use crate::support::{NOW, at, saved, start};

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
        // time in which a fault would show
        std::thread::sleep(Duration::from_millis(200));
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
    let saved = nd_test::in_time("the crash to be saved", move || {
        matches!(writer.record(&crash("A")), Recorded::Saved(_))
    });
    assert!(saved);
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
            let crashing = scope.spawn(|| {
                std::thread::sleep(Duration::from_micros(round * 97 % 5000));
                drop(saved_record(&writer, &crash("A")));
            });
            loop {
                let has_crashed = crashing.is_finished();
                if !session.update(None, &at(NOW)) {
                    break;
                }
                assert!(!has_crashed, "round {round}: saved after the crash");
            }
        });
        assert_eq!(
            saved(root).agent.exit_reason,
            ExitReason::SIGSEGV,
            "round {round}"
        );
    }
}
