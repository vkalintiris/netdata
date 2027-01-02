// SPDX-License-Identifier: GPL-3.0-or-later
//! Programs that a module runs and reads line by line.

use std::{process::Command, time::Duration};

use nd_collect_framework::{Helper, Line, Stop};

fn shell(script: &str) -> Command {
    let mut command = Command::new("sh");
    command.args(["-c", script]);
    command
}

#[test]
fn the_lines_and_the_exit_status_are_read() {
    let stop = Stop::default();
    let mut helper = Helper::spawn(shell("echo one; printf two; exit 3"), &stop).unwrap();
    assert_eq!(helper.line(None).unwrap(), Line::Is("one"));
    assert_eq!(helper.line(None).unwrap(), Line::Is("two"));
    assert_eq!(helper.line(None).unwrap(), Line::End);
    let status = helper.finish(Duration::from_secs(10)).unwrap();
    assert_eq!(status.unwrap().code(), Some(3));
}

#[test]
fn a_long_line_comes_in_pieces_and_nothing_is_lost() {
    let long = "head -c 20000 /dev/zero | tr '\\0' x";
    let stop = Stop::default();
    let mut helper = Helper::spawn(shell(long), &stop).unwrap();
    let mut size = 0;
    while let Line::Is(piece) = helper.line(None).unwrap() {
        size += piece.len();
    }
    assert_eq!(size, 20000);
}

#[test]
fn a_wait_ends_at_its_time_or_at_the_stop() {
    let stop = Stop::default();
    let mut helper = Helper::spawn(shell("exec sleep 1000"), &stop).unwrap();
    let soon = Some(std::time::Instant::now() + Duration::from_millis(30));
    assert_eq!(helper.line(soon).unwrap(), Line::TimedOut);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            // so that the wait below has most likely begun; it ends either way
            std::thread::sleep(Duration::from_millis(30));
            stop.set();
        });
        assert_eq!(helper.line(None).unwrap(), Line::Stopped);
    });
}

/// Linux only, for the `/proc` that tells whether a process is still there.
#[cfg(target_os = "linux")]
#[test]
fn what_a_helper_started_ends_with_it() {
    let stop = Stop::default();
    let mut helper = Helper::spawn(shell("sleep 1000 & echo $!; wait"), &stop).unwrap();
    let Line::Is(pid) = helper.line(None).unwrap() else {
        panic!("no line");
    };
    let sleeper = format!("/proc/{pid}/stat");
    drop(helper);
    nd_test::wait_until("the end of what the shell started", || {
        // a zombie waits for its new parent
        !std::fs::read_to_string(&sleeper).is_ok_and(|stat| !stat.contains(") Z "))
    });
}
