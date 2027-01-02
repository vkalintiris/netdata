// SPDX-License-Identifier: GPL-3.0-or-later
//! What the start of a program keeps of its caller, and how it is replaced. One test in a process of its own: it
//! changes what belongs to the whole process.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use exec_helpers::{limits, signals, sys};
use nix::sys::resource::{RLIM_INFINITY, Resource, getrlimit, setrlimit};

/// Ignores some signals and blocks one, resets all, and looks that nothing of it is left.
#[cfg(target_os = "macos")]
fn check_signals() {
    use nix::sys::signal::{SigSet, SigmaskHow, Signal, sigprocmask};

    let handler = |signal| {
        // SAFETY: all zero is a valid value, and the call writes one structure.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            assert_eq!(libc::sigaction(signal, std::ptr::null(), &mut action), 0);
            action.sa_sigaction
        }
    };
    let ignored = [libc::SIGHUP, libc::SIGPIPE, libc::SIGTERM, libc::SIGUSR2];
    for signal in ignored {
        // SAFETY: no handler is installed.
        unsafe { libc::signal(signal, libc::SIG_IGN) };
        assert_eq!(handler(signal), libc::SIG_IGN, "{signal}");
    }
    let blocked = SigSet::from(Signal::SIGUSR1);
    sigprocmask(SigmaskHow::SIG_BLOCK, Some(&blocked), None).expect("a mask");

    signals::reset_all();
    assert_eq!(ignored.map(handler), [libc::SIG_DFL; 4]);
    let mut left = SigSet::all();
    sigprocmask(SigmaskHow::SIG_BLOCK, None, Some(&mut left)).expect("a mask");
    assert_eq!(left.iter().count(), 0);
}

#[cfg(target_os = "linux")]
fn status(name: &str) -> u64 {
    let status = std::fs::read_to_string("/proc/thread-self/status").expect("our status");
    let field = status.lines().find_map(|line| line.strip_prefix(name));
    u64::from_str_radix(field.expect("the field").trim(), 16).expect("a mask")
}

fn seconds_left(timer: i32) -> i64 {
    // SAFETY: all zero is a valid value, and the call writes one structure.
    unsafe {
        let mut left: libc::itimerval = std::mem::zeroed();
        assert_eq!(libc::getitimer(timer as _, &mut left), 0);
        left.it_value.tv_sec
    }
}

/// Ignores some signals, resets all, and looks that nothing of it is left.
#[cfg(target_os = "linux")]
fn check_signals() {
    let ignored = [libc::SIGTERM, 32, libc::SIGRTMIN(), libc::SIGRTMAX()];
    let ignore = [libc::SIG_IGN as u64, 0, 0, 0, 0, 0, 0, 0];
    for signal in ignored {
        // SAFETY: the kernel only reads the structure, whose first word is the handler on the processors of the tests.
        let result = unsafe {
            libc::syscall(
                libc::SYS_rt_sigaction,
                signal,
                ignore.as_ptr(),
                0usize,
                8usize,
            )
        };
        assert_eq!(result, 0, "{signal}");
        assert_ne!(status("SigIgn:") & 1 << (signal - 1), 0, "{signal}");
    }
    signals::reset_all();
    assert_eq!(status("SigIgn:"), 0);
    assert_eq!(status("SigBlk:"), 0);
}

#[test]
fn signals_timers_and_limits_of_the_caller_go() {
    check_signals();

    let hour = libc::itimerval {
        it_interval: libc::timeval {
            tv_sec: 0,
            tv_usec: 0,
        },
        it_value: libc::timeval {
            tv_sec: 3600,
            tv_usec: 0,
        },
    };
    for timer in 0..=2 {
        // SAFETY: the structure lives through the call.
        assert_eq!(
            unsafe { libc::setitimer(timer as _, &hour, std::ptr::null_mut()) },
            0
        );
        assert_ne!(seconds_left(timer), 0);
    }
    sys::stop_timers().expect("no timers");
    assert_eq!([0, 1, 2].map(seconds_left), [0; 3]);

    // Only soft limits: a user could not raise the hard ones again.
    let unlimited = [
        Resource::RLIMIT_CPU,
        Resource::RLIMIT_FSIZE,
        Resource::RLIMIT_AS,
        Resource::RLIMIT_DATA,
    ];
    let no_hard_limit = unlimited
        .iter()
        .all(|resource| getrlimit(*resource).expect("a limit").1 == RLIM_INFINITY);
    let what = "session without hard limits for processor time, file size and memory";
    if !nd_test::has(what, no_hard_limit) {
        return;
    }
    for resource in unlimited {
        setrlimit(resource, 1 << 40, RLIM_INFINITY).expect("a soft limit");
    }
    limits::set_fixed().expect("the limits");
    for resource in unlimited {
        assert_eq!(getrlimit(resource), Ok((RLIM_INFINITY, RLIM_INFINITY)));
    }
    let stack = 8 * 1024 * 1024;
    assert_eq!(getrlimit(Resource::RLIMIT_STACK), Ok((stack, stack)));
    assert_eq!(getrlimit(Resource::RLIMIT_CORE), Ok((0, 0)));
    assert_eq!(getrlimit(Resource::RLIMIT_NOFILE), Ok((1024, 4096)));
}
