// SPDX-License-Identifier: GPL-3.0-or-later
//! What the kernel says about this process.

use std::{fs::File, hint::black_box, time::Duration};

use nix::time::{ClockId, clock_gettime};

use super::*;
use crate::files::{Descriptors, FileKind, OpenFiles};

fn scanned() -> (FreeBsd, u32) {
    let mut system = FreeBsd::new(Path::new(""), false).unwrap();
    system.begin_scan().unwrap();
    (system, std::process::id())
}

#[test]
fn this_process_is_described() {
    let (mut system, own) = scanned();
    let mut ids = Vec::new();
    system.processes(&mut ids).unwrap();
    assert!(ids.contains(&own));

    let stat = system.stat(own).unwrap();
    assert_eq!(stat.parent, std::os::unix::process::parent_id());
    assert!(!stat.kernel && stat.threads > 1);
    // it started a moment ago
    assert!(stat.started > 0 && system.uptime() >= stat.started);
    assert!(system.uptime() - stat.started < 600 * TICKS);
    let status = system.status(own).unwrap();
    assert_eq!(status.user, nix::unistd::geteuid().as_raw());
    assert_eq!(status.user_group, nix::unistd::getegid().as_raw());
    assert!(status.memory.resident > 100_000);
    assert!(status.memory.virtual_size > status.memory.resident);
    assert!(status.memory.resident < system.total_memory());

    let line = system.arguments_reader()(&own).unwrap();
    let program = std::env::args().next().unwrap();
    assert!(line.starts_with(program.as_bytes()));
    assert!(system.stat(u32::MAX).is_err());
}

#[test]
fn time_is_in_microseconds() {
    let (mut system, own) = scanned();
    let before = system.stat(own).unwrap();
    // processor time of this thread, which does not depend on how busy the machine is
    let used = || Duration::from(clock_gettime(ClockId::CLOCK_THREAD_CPUTIME_ID).unwrap());
    let start = used();
    while used() - start < Duration::from_millis(300) {
        black_box(own);
    }
    system.begin_scan().unwrap();
    let after = system.stat(own).unwrap();
    assert_eq!(after.started, before.started);
    let grown = after.own.minus(before.own).cpu;
    // the other tests of this process add to it
    assert!((20_000..20_000_000).contains(&(grown.user + grown.system)));
}

#[test]
fn open_files_have_kinds() {
    let (mut system, own) = scanned();
    let mut open = OpenFiles::new(60, 1);
    let mut before = Descriptors::default();
    system.open_files(own, &mut open.walk(&mut before)).unwrap();
    let _file = File::open("/etc/passwd").unwrap();
    let _pipe = std::io::pipe().unwrap();
    let mut after = Descriptors::default();
    system.open_files(own, &mut open.walk(&mut after)).unwrap();
    // other tests may open some too
    let grown = |kind| after.counts.of(kind as usize) - before.counts.of(kind as usize);
    assert!(grown(FileKind::File) >= 1);
    assert!(grown(FileKind::Pipe) >= 2);
    assert!(system.open_files_limit(own).unwrap().is_none_or(|n| n > 3));
}
