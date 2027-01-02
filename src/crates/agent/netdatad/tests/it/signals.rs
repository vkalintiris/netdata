// SPDX-License-Identifier: GPL-3.0-or-later
//! Signals that ask for nothing, and signals that arrive while the daemon starts.

use std::fs;

use nd_test::wait_until;
use nix::sys::signal::Signal;

use crate::agent::Agent;

// it asks by numbers of Linux
#[cfg(target_os = "linux")]
#[test]
fn signals_that_ask_for_nothing_do_not_end_it() {
    let agent = Agent::new();
    let running = agent.start();
    let pid = running.pid();
    // a mask of signals, such as `SigIgn`
    let mask = |name: &str| {
        let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
        let line = status.lines().find(|line| line.starts_with(name)).unwrap();
        u64::from_str_radix(line.split_whitespace().nth(1).unwrap(), 16).unwrap()
    };
    // the C library keeps those below it for itself: musl has one more of them
    let first_real_time = libc::SIGRTMIN();
    // USR1, ALRM, STKFLT, TSTP, VTALRM, PROF, IO, PWR, and real-time ones
    for signal in [10, 14, 16, 20, 26, 27, 29, 30, first_real_time, 36, 64] {
        // `nix` has no real-time signals
        let mut kill = agent.command("/bin/sh");
        kill.args(["-c", &format!("kill -{signal} {pid}")]);
        assert!(kill.status().unwrap().success());
    }
    wait_until("the signals to arrive", || {
        mask("SigPnd") | mask("ShdPnd") == 0
    });
    assert!(agent.is_ready());
    // children would inherit these two, but not a handler
    assert_eq!(mask("SigBlk"), 0);
    let ignored = mask("SigIgn");
    for signal in [10, 14, 15, first_real_time] {
        assert_eq!(ignored & (1 << (signal - 1)), 0, "signal {signal}");
    }
    running.stop();
}

#[cfg(target_os = "macos")]
#[test]
fn signals_that_ask_for_nothing_do_not_end_it() {
    let agent = Agent::new();
    let running = agent.start();
    for signal in nd_sys::unix::harmless_signals() {
        running.signal(Signal::try_from(signal).unwrap());
    }
    // this one is logged, and it comes after the others
    running.signal(Signal::SIGHUP);
    wait_until("SIGHUP", || agent.log().contains("SIGHUP"));
    assert!(agent.is_ready());
    running.stop();
}

/// The start is held where it saves its GUID, by the lock of another process that does the same.
#[test]
fn signals_that_arrive_during_the_start_wait_for_it() {
    for exit in [Signal::SIGTERM, Signal::SIGINT, Signal::SIGQUIT] {
        let agent = Agent::new();
        fs::create_dir(agent.at("lib/registry")).unwrap();
        let guid = agent.at("lib/registry/netdata.public.unique.id");
        let lock = fs::File::create(guid.with_extension("id.lock")).unwrap();
        lock.lock().unwrap();
        let mut running = agent.spawn(&mut agent.in_foreground());
        wait_until("the start to make a GUID", || {
            assert_eq!(running.ended(), None);
            agent.log().contains("generating a new GUID")
        });

        for signal in [Signal::SIGHUP, Signal::SIGUSR2, Signal::SIGUSR1, exit] {
            running.signal(signal);
        }
        assert_eq!(running.ended(), None);
        assert!(!guid.exists() && !agent.log().contains("netdata started on pid"));
        drop(lock);

        let ended = running.end();
        assert!(ended.success(), "{exit}: {ended}\n{}", agent.log());
        assert!(agent.log().contains("netdata started on pid") && guid.exists());
        assert!(!agent.at("run/netdata.pid").exists());
        assert_eq!(agent.status()["agent"]["status"], "exited");
        assert!(agent.next_start().contains("exit instructed"));
    }
}
