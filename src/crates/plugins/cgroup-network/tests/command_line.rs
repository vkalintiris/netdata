// SPDX-License-Identifier: GPL-3.0-or-later
//! The program as a whole, for what needs no rights: run by a user it ends at once, run as root it refuses the pid.

use std::{
    io::Read,
    process::{Command, Stdio},
};

use nd_test::Running;

#[test]
fn it_ends_without_output_and_ignores_the_time_zone() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("zone");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();

    // it logs a line, whose time would be formatted by the zone of the file, and a FIFO has no writer
    let mut command = Command::new(env!("CARGO_BIN_EXE_cgroup-network"));
    command
        .args(["--pid", "0"])
        .env("TZ", &fifo)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = Running::start(&mut command);
    let status = child.end();
    let (mut out, mut errors) = (Vec::new(), Vec::new());
    child.stdout.take().unwrap().read_to_end(&mut out).unwrap();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_end(&mut errors)
        .unwrap();
    let expected = if nix::unistd::geteuid().is_root() {
        2
    } else {
        1
    };
    assert_eq!(status.code(), Some(expected));
    assert!(out.is_empty());
    assert!(!errors.is_empty());
}
