// SPDX-License-Identifier: GPL-3.0-or-later
#[cfg(unix)]
use nd_test::Running;

use crate::daemon::spawn;

/// Asks a program to end, as the daemon does.
#[cfg(unix)]
fn terminate(child: &Running) {
    use nix::sys::signal::{Signal, kill};
    let pid = nix::unistd::Pid::from_raw(i32::try_from(child.id()).unwrap());
    kill(pid, Signal::SIGTERM).unwrap();
}

#[cfg(unix)]
#[test]
fn it_ends_by_a_signal_and_not_by_a_closed_stdin() {
    let mut daemon = spawn(&["1", "as", "collector"]);
    daemon.close_stdin();
    daemon.until("END");
    daemon.until("END");
    terminate(&daemon.child);
    assert_eq!(daemon.end().code, Some(0));
}

/// There are no signals.
#[cfg(windows)]
#[test]
fn it_ends_by_a_closed_stdin() {
    let mut daemon = spawn(&["1", "as", "collector"]);
    daemon.until("END");
    daemon.close_stdin();
    let ended = daemon.end();
    assert_eq!(ended.code, Some(0), "{ended:?}");
}

/// Somebody runs it by hand.
#[cfg(windows)]
#[test]
fn it_goes_on_with_nothing_to_read() {
    let nothing = std::process::Stdio::null();
    let daemon = crate::daemon::spawn_with(&["1", "as", "collector"], nothing);
    for _ in 0..3 {
        daemon.until("END");
    }
}

#[test]
fn it_ends_without_a_reader() {
    let mut daemon = spawn(&["1", "as", "collector"]);
    daemon.until("END");
    daemon.close_stdout();
    assert_eq!(daemon.end().code, Some(0));
}

#[test]
fn it_ends_when_it_is_time_to_start_again() {
    assert_eq!(spawn(&["as", "restarted"]).end().code, Some(0));
}

#[test]
fn without_a_module_that_works_it_disables_itself() {
    let ended = spawn(&["as", "disabled"]).end();
    assert_eq!(ended.code, Some(1));
    assert_eq!(ended.lines, ["DISABLE"]);
    let reason = "nothing to collect here (nothing: not here)";
    assert!(ended.log.contains(reason), "{ended:?}");
}

#[test]
fn a_module_can_ask_for_a_new_start() {
    let ended = spawn(&["as", "again"]).end();
    assert_eq!((ended.code, ended.lines.len()), (Some(0), 0), "{ended:?}");
    assert!(ended.log.contains("from the start"), "{ended:?}");
}

#[test]
fn a_module_can_end_the_program() {
    let ended = spawn(&["1", "as", "lost"]).end();
    assert_eq!(ended.code, Some(1));
    let has = |line: &str| ended.lines.iter().any(|one| one == line);
    assert!(!has("DISABLE"), "{ended:?}");
    assert!(has("SET \"ticks\" = 1"), "{ended:?}");
    assert!(ended.log.contains("the server is gone"), "{ended:?}");
}

#[test]
fn it_ends_when_all_modules_hang() {
    let ended = spawn(&["1", "as", "stuck"]).end();
    assert_eq!((ended.code, ended.lines.len()), (Some(1), 0), "{ended:?}");
    for report in [
        "the module stuck is stuck",
        "the module stuck start is stuck",
        "nothing works any more",
    ] {
        assert!(ended.log.contains(report), "{report}: {ended:?}");
    }
}

#[test]
fn one_module_that_hangs_does_not_end_it() {
    let daemon = spawn(&["1", "as", "half stuck"]);
    for _ in 0..5 {
        daemon.until("END");
    }
    let ended = daemon.quit();
    assert_eq!(ended.code, Some(0));
    let reports = ended.log.matches("the module stuck is stuck").count();
    assert_eq!(reports, 1, "{ended:?}");
}

/// Whatever the body or the pipe does, a signal ends it. On Windows the daemon ends the job.
#[cfg(unix)]
#[test]
fn a_signal_ends_it_when_something_hangs() {
    use std::{io::Read, process::Stdio};

    for role in ["wait", "flood"] {
        let mut command = crate::daemon::plugin(&["as", role]);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = Running::start(&mut command);
        // it is at work, and from here on nobody reads
        let stdout = child.stdout.as_mut().unwrap();
        stdout.read_exact(&mut [0]).unwrap();
        assert!(child.try_wait().unwrap().is_none(), "{role}");
        terminate(&child);
        assert_eq!(child.end().code(), Some(0), "{role}");
    }
}

/// The last word to the daemon does not hold up the end. Only Linux tells what fits into a pipe.
#[cfg(target_os = "linux")]
#[test]
fn it_ends_when_nobody_reads_why() {
    use nix::fcntl::{FcntlArg, fcntl};
    use std::process::Stdio;

    let (_reader, writer) = std::io::pipe().unwrap();
    let size = fcntl(&writer, FcntlArg::F_GETPIPE_SZ).unwrap();
    let mut command = crate::daemon::plugin(&["as", &format!("full {size}")]);
    command
        .stdin(Stdio::null())
        .stdout(writer)
        .stderr(Stdio::null());
    assert_eq!(Running::start(&mut command).end().code(), Some(1));
}
