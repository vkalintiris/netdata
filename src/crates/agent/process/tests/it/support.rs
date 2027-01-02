// SPDX-License-Identifier: GPL-3.0-or-later
//! A spawner for the tests of Unix, and what became of a process.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use nd_process::{
    Command, Grace, Limits, Spawner, StderrKind, StderrLimits, StderrLine, StderrLog,
};
use nd_test::{LIMIT, wait_until_async};

#[derive(Default)]
pub struct Collected(pub Mutex<Vec<(String, String, StderrKind)>>);

impl StderrLog for Collected {
    fn line(&self, line: StderrLine<'_>) {
        self.0
            .lock()
            .unwrap()
            .push((line.name.to_owned(), line.text.to_owned(), line.kind));
    }
}

pub fn spawner_with(limits: StderrLimits) -> (Spawner, Arc<Collected>) {
    let log = Arc::new(Collected::default());
    (Spawner::new(log.clone(), limits).unwrap(), log)
}

pub fn spawner() -> Spawner {
    spawner_with(StderrLimits::default()).0
}

pub fn limits() -> Limits {
    Limits {
        timeout: LIMIT,
        max_output: 1 << 20,
    }
}

/// For a child that does not end when it is asked to.
pub fn impatient() -> Grace {
    Grace {
        eof: Duration::from_millis(100),
        term: Duration::from_secs(1),
    }
}

pub async fn output(spawner: &Spawner, command: Command) -> String {
    let out = spawner.run(command, limits()).await.unwrap();
    assert!(out.ended.success(), "{}", out.ended);
    String::from_utf8(out.stdout).unwrap()
}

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

/// Running, or a zombie that nobody reaped.
pub fn exists(pid: i32) -> bool {
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok()
}

/// Running: an orphan that another process has yet to reap does not count.
pub fn alive(pid: i32) -> bool {
    state_and_parent(pid).is_some_and(|(state, _)| !state.starts_with('Z'))
}

/// The pids that a script wrote into a file, once there are `count`. What is to be ended by us sleeps for 180 seconds: if it
/// ended by itself within the two times that a test waits, for this and for its end, the test would pass without us.
pub async fn pids(path: &std::path::Path, count: usize) -> Vec<i32> {
    let read = || -> Vec<i32> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .split_whitespace()
            .filter_map(|p| p.parse().ok())
            .collect()
    };
    wait_until_async("the pids of a script", || read().len() >= count).await;
    read()
}
