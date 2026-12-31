// SPDX-License-Identifier: GPL-3.0-or-later
//! What the start of a program keeps of its caller, and how it is replaced. One test in a process of its own: it
//! changes what belongs to the whole process.
#![cfg(target_os = "linux")]

use std::fs;

use exec_helpers::{limits, signals, sys};
use nix::sys::resource::{RLIM_INFINITY, Resource, getrlimit, setrlimit};

fn status(name: &str) -> u64 {
    let status = fs::read_to_string("/proc/thread-self/status").expect("our status");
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

#[test]
fn signals_timers_and_limits_of_the_caller_go() {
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
    for resource in unlimited {
        let (_, hard) = getrlimit(resource).expect("a limit");
        if hard != RLIM_INFINITY {
            eprintln!("not tested: this session has a hard limit for {resource:?}");
            return;
        }
        setrlimit(resource, 1 << 40, hard).expect("a soft limit");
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
