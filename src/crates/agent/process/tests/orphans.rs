// SPDX-License-Identifier: GPL-3.0-or-later
//! A daemon that is killed leaves no children behind. The test binary runs itself again as that daemon.

#![cfg(unix)]

mod common;

use std::io::Write as _;
use std::time::Duration;

use common::*;
use nd_process::{Command, Signal};

const ROLE: &str = "ND_PROCESS_TEST_DAEMON";

#[tokio::test]
async fn daemon_role() {
    let Ok(file) = std::env::var(ROLE) else {
        return;
    };
    let spawner = spawner();
    let mut keep = Vec::new();
    for script in [
        "sleep 60 & echo $$ $! >>F; wait",
        "trap '' TERM HUP; sleep 60 & echo $$ $! >>F; while :; do sleep 1; done",
    ] {
        keep.push(
            spawner
                .spawn(&Command::shell(script.replace('F', &file)))
                .unwrap(),
        );
    }
    // one that ended: its group must be forgotten
    let mut gone = spawner.spawn(&Command::shell("exit 0")).unwrap();
    gone.wait().await;
    // The keeper knows the groups from here on. The scripts may write their numbers before that.
    let mut file = std::fs::File::options()
        .create(true)
        .append(true)
        .open(file)
        .unwrap();
    writeln!(file, "{}", std::process::id()).unwrap();
    tokio::time::sleep(Duration::from_secs(60)).await;
}

#[tokio::test]
async fn killing_the_daemon_ends_the_groups() {
    for signal in [Signal::SIGKILL, Signal::SIGTERM] {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("p");
        let mut daemon = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "daemon_role"])
            .env(ROLE, &file)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // four of the scripts and the daemon itself
        let started = pids(&file, 5).await;
        assert!(started.iter().all(|&p| alive(p)));
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(daemon.id() as i32), signal).unwrap();
        daemon.wait().unwrap();
        wait_until("the children", || started.iter().all(|&p| !alive(p))).await;
    }
}
