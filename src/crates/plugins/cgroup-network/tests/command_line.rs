// SPDX-License-Identifier: GPL-3.0-or-later
//! The program as a whole, for what needs no rights: run by a user it ends at once, run as root it refuses the pid.

use std::{
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[test]
fn it_ends_without_output_and_ignores_the_time_zone() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("zone");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();

    // it logs a line, whose time would be formatted by the zone of the file, and a FIFO has no writer
    let mut child = Command::new(env!("CARGO_BIN_EXE_cgroup-network"))
        .args(["--pid", "0"])
        .env("TZ", &fifo)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > Duration::from_secs(30) {
            child.kill().unwrap();
            panic!("it hangs");
        }
        thread::sleep(Duration::from_millis(20));
    }
    let output = child.wait_with_output().unwrap();
    let expected = if nix::unistd::geteuid().is_root() {
        2
    } else {
        1
    };
    assert_eq!(output.status.code(), Some(expected));
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());
}
