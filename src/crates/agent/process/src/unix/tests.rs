// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;

use nd_sys::unix::has_exited;
use nd_test::{LIMIT, wait_until_async};
use nix::sys::signal::kill;
use nix::unistd::Pid;

use super::*;
use crate::{Spawner, StderrLimits, Stdin, TracingLog, default_path};

/// Running, or a zombie that nobody reaped.
fn exists(pid: Pid) -> bool {
    kill(pid, None).is_ok()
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
    wait_until_async("the end of the keeper", || {
        has_exited(first.as_raw()).unwrap()
    })
    .await;

    let mut child = spawner.spawn(&Command::shell("exit 0")).unwrap();
    assert!(child.wait().await.success());
    let second = spawner.guardian().pid().unwrap();
    assert_ne!(first, second);
    assert!(!has_exited(second.as_raw()).unwrap(), "ours, and it runs");
    wait_until_async("the old keeper to be reaped", || !exists(first)).await;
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

    wait_until_async("the child to be reaped and forgotten", || {
        !exists(pid) && spawner.guardian().groups() == 0
    })
    .await;
}

#[tokio::test]
async fn a_signal_to_a_child_that_has_just_ended_is_no_error() {
    let _turn = crate::SPAWNING.lock().await;
    let log = Arc::new(TracingLog::new(|_| {}));
    let spawner = Spawner::new(log, StderrLimits::default()).unwrap();
    let process = start(&Command::shell("exit 3"), spawner.guardian())
        .unwrap()
        .process;
    wait_until_async("the end of the child", || {
        has_exited(process.id().cast_signed()).unwrap()
    })
    .await;
    assert!(process.end(crate::child::Sent::Term));
    let ended = process.ended().await.unwrap();
    assert_eq!(ended.status.unwrap().code(), Some(3));
    assert!(!process.end(crate::child::Sent::Term), "it is reaped");
}

#[tokio::test]
async fn a_child_that_was_gone_at_once_is_not_waited_for() {
    let _turn = crate::SPAWNING.lock().await;
    let (read, write) = std::io::pipe().unwrap();
    drop(read);
    let stdin = Stdin::new(write.into()).unwrap();
    let written = tokio::time::timeout(LIMIT, stdin.write_all(b"HELLO\n"));
    let error = written.await.unwrap().unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
}

#[test]
fn without_a_path_children_get_the_one_of_c() {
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
