// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;

use std::time::Duration;

use nix::sys::signal::kill;
use nix::unistd::Pid;

use super::*;
use crate::{Spawner, StderrLimits, Stdin, TracingLog, default_path};

/// The state of a process and its parent. Not every system has `/proc`, nor every container `ps`.
#[cfg(not(target_os = "macos"))]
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

/// The same. `ps` is setuid root on macOS, and does not run where such programs may not.
#[cfg(target_os = "macos")]
fn state_and_parent(pid: i32) -> Option<(String, i32)> {
    let (parent, is_zombie) = nd_sys::macos::parent_and_is_zombie(pid)?;
    let state = if is_zombie { "Z" } else { "R" };
    Some((state.to_owned(), parent.cast_signed()))
}

fn parent_of(pid: Pid) -> Option<i32> {
    Some(state_and_parent(pid.as_raw())?.1)
}

#[tokio::test]
async fn a_dead_keeper_is_replaced() {
    let _turn = crate::SPAWNING.lock().await;
    let log = Arc::new(TracingLog::new(|_| {}));
    let spawner = Spawner::new(log, StderrLimits::default()).unwrap();
    let first = spawner.guardian().pid().unwrap();
    // ours: the spawner started it a moment ago
    kill(first, Signal::SIGKILL).unwrap();
    // the zombie is left until the next child tells the keeper about itself
    while !nd_sys::unix::has_exited(first.as_raw()).unwrap() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let mut child = spawner.spawn(&Command::shell("exit 0")).unwrap();
    assert!(child.wait().await.success());
    let second = spawner.guardian().pid().unwrap();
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
    let mut command = Command::new("sleep");
    command.arg("60");
    let mut started = start(&command, spawner.guardian()).unwrap();
    let pid = Pid::from_raw(started.process.id().cast_signed());
    // not a pipe, which the runtime refuses
    started.stdout = Some(std::fs::File::open("/dev/null").unwrap().into());
    assert!(spawner.adopt(started).is_err());

    for _ in 0..200 {
        if parent_of(pid).is_none() && spawner.guardian().groups() == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the child was left behind");
}

#[tokio::test]
async fn a_signal_to_a_child_that_has_just_ended_is_no_error() {
    let _turn = crate::SPAWNING.lock().await;
    let log = Arc::new(TracingLog::new(|_| {}));
    let spawner = Spawner::new(log, StderrLimits::default()).unwrap();
    let process = start(&Command::shell("exit 3"), spawner.guardian())
        .unwrap()
        .process;
    while !nd_sys::unix::has_exited(process.id().cast_signed()).unwrap() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(process.end(crate::child::Sent::Term));
    let ended = process.ended().await.unwrap();
    assert_eq!(ended.status.unwrap().code(), Some(3));
    assert!(!process.end(crate::child::Sent::Term), "it is reaped");
}

#[tokio::test]
async fn a_child_that_was_gone_at_once_is_not_waited_for() {
    let (read, write) = std::io::pipe().unwrap();
    drop(read);
    let stdin = Stdin::new(write.into()).unwrap();
    let written = tokio::time::timeout(Duration::from_secs(5), stdin.write_all(b"HELLO\n"));
    let error = written.await.unwrap().unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
}

#[test]
fn path_of_c() {
    assert_eq!(
        default_path(None),
        "/bin:/usr/bin:/sbin:/usr/sbin:/usr/local/bin:/usr/local/sbin"
    );
}

#[test]
fn the_command_line_of_a_plugin() {
    // C: "exec %s %d %s"
    assert_eq!(
        plugin_line(Path::new("/usr/libexec/go.d.plugin"), 1, "debug -m x"),
        "exec /usr/libexec/go.d.plugin 1 debug -m x"
    );
    assert_eq!(
        plugin_line(Path::new("/a b/it's.plugin"), 5, ""),
        r#"exec '/a b/it'\''s.plugin' 5 "#
    );
}
