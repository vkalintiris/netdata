// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;

use nix::sys::signal::kill;

use super::*;
use crate::stderr::TracingLog;

/// The state of a process and its parent. Not every system has `/proc`, nor every container `ps`.
fn state_and_parent(pid: i32) -> Option<(String, i32)> {
    let text = if std::path::Path::new("/proc/self/stat").exists() {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        stat.rsplit(") ").next()?.to_owned()
    } else {
        let mut ps = std::process::Command::new("ps");
        ps.args(["-o", "state=", "-o", "ppid=", "-p", &pid.to_string()]);
        String::from_utf8(ps.output().ok()?.stdout).ok()?
    };
    let mut words = text.split_whitespace();
    Some((words.next()?.to_owned(), words.next()?.parse().ok()?))
}

fn parent_of(pid: Pid) -> Option<i32> {
    Some(state_and_parent(pid.as_raw())?.1)
}

#[tokio::test]
async fn a_dead_keeper_is_replaced() {
    let _turn = crate::SPAWNING.lock().await;
    let log = Arc::new(TracingLog::new(|_| {}));
    let spawner = Spawner::new(log, StderrLimits::default()).unwrap();
    let first = spawner.keeper_pid().unwrap();
    // ours: the spawner started it a moment ago
    kill(first, Signal::SIGKILL).unwrap();
    // the zombie is left until the next child tells the keeper about itself
    let ended = WaitPidFlag::WEXITED | WaitPidFlag::WNOWAIT;
    waitid(Id::Pid(first), ended).unwrap();

    let mut child = spawner.spawn(&Command::shell("exit 0")).unwrap();
    assert!(child.wait().await.success());
    let second = spawner.keeper_pid().unwrap();
    assert_ne!(first, second);
    assert_eq!(parent_of(second), Some(Pid::this().as_raw()));
    for _ in 0..200 {
        if parent_of(first).is_none() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the old keeper was not reaped");
}

#[tokio::test]
async fn a_child_whose_pipe_cannot_be_registered_is_ended_and_reaped() {
    let _turn = crate::SPAWNING.lock().await;
    let log = Arc::new(TracingLog::new(|_| {}));
    let spawner = Spawner::new(log, StderrLimits::default()).unwrap();
    let exits = signal(SignalKind::child()).unwrap();
    let mut command = Command::new("sleep");
    command.arg("60");
    let mut started = command.start().unwrap();
    let pid = started.pid;
    // not a pipe, which the runtime refuses
    started.stdout = Some(std::fs::File::open("/dev/null").unwrap().into());
    assert!(spawner.adopt(false, started, exits).is_err());

    for _ in 0..200 {
        if parent_of(pid).is_none() && spawner.keeper_groups() == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the child was left behind");
}
