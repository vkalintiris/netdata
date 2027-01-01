// SPDX-License-Identifier: GPL-3.0-or-later
//! What the kernel says about this process.

use std::{
    hint::black_box,
    time::{Duration, Instant},
};

use nix::time::{ClockId, clock_gettime};

use super::*;
use crate::files::{Descriptors, FileKind, OpenFiles};

fn scanned() -> (MacOs, u32) {
    let mut system = MacOs::new(Path::new(""), false).unwrap();
    system.begin_scan().unwrap();
    (system, std::process::id())
}

#[test]
fn this_process_is_described() {
    let (mut system, own) = scanned();
    let mut ids = Vec::new();
    system.processes(&mut ids).unwrap();
    assert!(ids.contains(&own) && !ids.contains(&0));

    let stat = system.stat(own).unwrap();
    assert_eq!(stat.parent, std::os::unix::process::parent_id());
    assert!(!stat.kernel && stat.threads > 1);
    assert_eq!(stat.state, State::Running);
    // it started a moment ago
    assert!(stat.started > 0 && system.uptime() >= stat.started);
    assert!(system.uptime() - stat.started < 600 * TICKS);
    let status = system.status(own).unwrap();
    assert_eq!(status.user, geteuid().as_raw());
    assert_eq!(status.user_group, nix::unistd::getegid().as_raw());
    assert!(status.memory.resident > 100_000);
    assert!(status.memory.resident < system.total_memory());

    let line = system.arguments_reader()(&own).unwrap();
    let program = std::env::args().next().unwrap();
    assert!(line.starts_with(program.as_bytes()));
    assert!(system.stat(u32::MAX).is_err());
    // no bundle, and not of Apple; the first process keeps its name
    let group = system.group_reader();
    assert_eq!((group(&own), group(&1)), (None, None));
    assert!(system.caller_may_see_arguments(status.user));
    assert!(getuid().is_root() || !system.caller_may_see_arguments(0));
}

#[test]
fn time_is_in_nanoseconds() {
    let (mut system, own) = scanned();
    let before = system.stat(own).unwrap();
    // processor time of this thread, which does not depend on how busy the machine is
    let used = || Duration::from(clock_gettime(ClockId::CLOCK_THREAD_CPUTIME_ID).unwrap());
    let start = used();
    while used() - start < Duration::from_millis(200) {
        black_box(own);
    }
    system.begin_scan().unwrap();
    let after = system.stat(own).unwrap();
    assert_eq!(after.started, before.started);
    let grown = after.own.minus(before.own).cpu;
    // the other tests of this process add to it
    assert!((150_000_000..60_000_000_000).contains(&(grown.user + grown.system)));
}

#[test]
fn a_zombie_keeps_what_it_did() {
    use std::process::{Command, Stdio};

    let mut child = Command::new("/bin/sh");
    child.args([
        "-c",
        "i=0; while [ $i -lt 20000 ]; do i=$((i+1)); done; read line",
    ]);
    let mut child = child.stdin(Stdio::piped()).spawn().unwrap();
    let (mut system, _) = scanned();
    let id = child.id();
    let until = |system: &mut MacOs, done: &dyn Fn(&Stat) -> bool| {
        let begin = Instant::now();
        loop {
            system.begin_scan().unwrap();
            let stat = system.stat(id).unwrap();
            if done(&stat) {
                return stat;
            }
            assert!(begin.elapsed() < Duration::from_secs(20));
        }
    };
    let alive = until(&mut system, &|stat| {
        stat.state == State::Sleeping && stat.own.cpu.user > 1_000_000
    });
    drop(child.stdin.take());
    let zombie = until(&mut system, &|stat| stat.state == State::Zombie);
    assert!(zombie.own.cpu.user >= alive.own.cpu.user);
    assert_eq!((zombie.command, zombie.threads), (alive.command, 0));
    child.wait().unwrap();
    system.begin_scan().unwrap();
    assert!(system.stat(id).is_err());
}

/// It takes milliseconds to give back the memory, and the kernel does not call it a zombie yet.
#[test]
fn a_process_that_ends_slowly_is_never_lost() {
    use std::{
        io::Read as _,
        process::{Command, Stdio},
    };

    for _ in 0..4 {
        let mut child = Command::new("/usr/bin/perl");
        child.args(["-e", "$| = 1; $a = 'x' x (200 << 20); print 1; <STDIN>"]);
        child.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = child.spawn().unwrap();
        let out = child.stdout.as_mut().unwrap();
        out.read_exact(&mut [0]).unwrap();
        let (mut system, _) = scanned();
        let alive = system.stat(child.id()).unwrap();
        assert!(alive.own.cpu.system > 0);
        drop(child.stdin.take());
        let begin = Instant::now();
        loop {
            system.begin_scan().unwrap();
            let stat = system.stat(child.id()).unwrap();
            assert!(stat.own.cpu.system >= alive.own.cpu.system);
            if super::parent_and_is_zombie(child.id().cast_signed())
                .unwrap()
                .1
            {
                break;
            }
            assert!(begin.elapsed() < Duration::from_secs(20));
        }
        child.wait().unwrap();
    }
}

/// Of a child, since the other tests open and close files of this process meanwhile.
#[test]
fn open_files_have_kinds() {
    use std::{
        io::{self, Read as _, Write as _},
        process::{Command, Stdio},
    };

    let script = "$| = 1; print 1; <STDIN>; \
                  open($files[$_], '<', '/etc/hosts') or die for 0..2; \
                  pipe($pipes[2 * $_], $pipes[2 * $_ + 1]) or die for 0..1; \
                  print 2; <STDIN>";
    let mut child = Command::new("/usr/bin/perl");
    child.args(["-e", script]);
    child.stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut child = child.spawn().unwrap();
    let id = child.id();
    let (mut to, mut from) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());

    let (mut system, _) = scanned();
    let mut open = OpenFiles::new(60, 1);
    let mut counted = || {
        from.read_exact(&mut [0]).unwrap();
        let begin = Instant::now();
        loop {
            system.begin_scan().unwrap();
            let mut found = Descriptors::default();
            let answer = system.open_files(id, &mut open.walk(&mut found));
            match answer {
                // on a busy machine the answer can be late; the next scan asks again
                Err(error) if error.kind() == io::ErrorKind::TimedOut => {
                    assert!(begin.elapsed() < Duration::from_secs(60), "{error}");
                }
                answer => {
                    answer.unwrap();
                    return found.counts;
                }
            }
        }
    };
    let before = counted();
    to.write_all(b"\n").unwrap();
    let after = counted();
    drop(to);
    assert!(child.wait().unwrap().success());

    let grown = |kind| after.of(kind as usize) - before.of(kind as usize);
    assert_eq!(grown(FileKind::File), 3);
    assert_eq!(grown(FileKind::Pipe), 4);
}
