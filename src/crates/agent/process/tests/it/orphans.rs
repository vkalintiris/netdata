// SPDX-License-Identifier: GPL-3.0-or-later
//! A daemon that is killed leaves no children behind. The daemon is this test again, in a process of its own.

use std::io::Write as _;
use std::path::Path;

use nd_process::{Command, Signal};
use nd_test::{LIMIT, Running, wait_until_async};
use nix::{sys::signal::kill, unistd::Pid};

use crate::support::{alive, pids, spawner};

/// Starts two scripts that write their numbers and those of their own children into `file`, and waits to be killed.
async fn play_the_daemon(file: &Path) {
    let spawner = spawner();
    let mut keep = Vec::new();
    // they end by themselves some time, should nobody else end them: see `pids`
    for script in [
        "sleep 180 & echo $$ $! >>F; wait",
        "trap '' TERM HUP; sleep 180 & echo $$ $! >>F; wait",
    ] {
        let script = script.replace('F', file.to_str().unwrap());
        keep.push(spawner.spawn(&Command::shell(script)).unwrap());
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
    // in one write, or a line of a script could come between the number and the end of its line
    let line = format!("{}\n", std::process::id());
    file.write_all(line.as_bytes()).unwrap();
    tokio::time::sleep(LIMIT).await;
}

#[tokio::test]
async fn killing_the_daemon_ends_the_groups() {
    if let Some(file) = nd_test::part() {
        return play_the_daemon(Path::new(&file)).await;
    }
    for signal in [Signal::SIGKILL, Signal::SIGTERM] {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pids");
        let mut daemon = nd_test::this_test!().as_part(file.to_str().unwrap());
        let mut daemon = Running::start(daemon.stdout(std::process::Stdio::null()));
        // four of the scripts and the daemon itself
        let started = pids(&file, 5).await;
        assert!(started.iter().all(|&p| alive(p)));
        kill(Pid::from_raw(daemon.id().cast_signed()), signal).unwrap();
        daemon.end();
        wait_until_async("the children", || started.iter().all(|&p| !alive(p))).await;
    }
}
