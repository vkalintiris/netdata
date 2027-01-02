// SPDX-License-Identifier: GPL-3.0-or-later
//! The expected decisions are read from `pluginsd_worker_thread_handle_{success,error,failure}()`.

use std::os::unix::process::ExitStatusExt as _;
use std::process::ExitStatus;

use nix::sys::signal::Signal;

use super::*;

fn exit(code: i32) -> Ended {
    Ended {
        status: Some(ExitStatus::from_raw(code << 8)),
        sent: Sent::Nothing,
    }
}

fn signalled(signal: Signal, sent: Sent) -> Ended {
    Ended {
        status: Some(ExitStatus::from_raw(signal as i32)),
        sent,
    }
}

fn run(history: &mut History, collections: u64, end: End, ended: Ended) -> Next {
    history.judge(Report { collections, end }, &ended, 2)
}

const SOON: Next = Next::Restart(Duration::from_secs(2));
const LATER: Next = Next::Restart(Duration::from_secs(20));

#[test]
fn a_clean_exit_without_data_is_tried_eleven_times() {
    let mut h = History::default();
    for _ in 0..10 {
        assert_eq!(run(&mut h, 0, End::Closed, exit(0)), LATER);
    }
    assert_eq!(
        run(&mut h, 0, End::Closed, exit(0)),
        Next::GiveUp(GiveUp::TooManyFailures)
    );
}

#[test]
fn a_clean_exit_after_data_is_restarted_for_ever() {
    let mut h = History::default();
    assert_eq!(run(&mut h, 5, End::Closed, exit(0)), SOON);
    for _ in 0..50 {
        assert_eq!(run(&mut h, 0, End::Closed, exit(0)), SOON);
    }
}

#[test]
fn a_failure_without_any_data_gives_up_at_once() {
    for ended in [exit(1), exit(127)] {
        assert_eq!(
            run(&mut History::default(), 0, End::Closed, ended),
            Next::GiveUp(GiveUp::NeverCollected)
        );
    }
    assert_eq!(
        run(&mut History::default(), 0, End::ProtocolError, exit(0)),
        Next::GiveUp(GiveUp::NeverCollected)
    );
}

#[test]
fn a_failure_after_data_is_retried_until_too_many() {
    let mut h = History::default();
    assert_eq!(run(&mut h, 1, End::Closed, exit(1)), LATER);
    for _ in 0..10 {
        assert_eq!(run(&mut h, 0, End::Closed, exit(1)), LATER);
    }
    assert_eq!(
        run(&mut h, 0, End::Closed, exit(1)),
        Next::GiveUp(GiveUp::TooManyFailures)
    );
}

#[test]
fn a_signal_of_ours_or_a_closed_pipe_is_no_failure() {
    let collected = || History {
        collections: 1,
        serial_failures: 0,
    };
    let abnormal = Next::GiveUp(GiveUp::ExitedAbnormally);
    for (ended, next) in [
        (signalled(Signal::SIGTERM, Sent::Term), SOON),
        (signalled(Signal::SIGPIPE, Sent::Nothing), SOON),
        (signalled(Signal::SIGKILL, Sent::Nothing), LATER),
        (signalled(Signal::SIGKILL, Sent::Kill), abnormal),
        (signalled(Signal::SIGSEGV, Sent::Nothing), abnormal),
    ] {
        assert_eq!(
            run(&mut collected(), 1, End::Closed, ended),
            next,
            "{ended}"
        );
    }
}

#[test]
fn a_retry_is_not_a_failure_and_disable_is_final() {
    let mut h = History::default();
    for _ in 0..20 {
        assert_eq!(run(&mut h, 0, End::Retry, exit(1)), SOON);
    }
    assert_eq!(h.serial_failures, 0);
    assert_eq!(
        run(&mut h, 3, End::Disabled, exit(0)),
        Next::GiveUp(GiveUp::Disabled)
    );
}
