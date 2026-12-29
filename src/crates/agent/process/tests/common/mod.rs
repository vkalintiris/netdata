// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(dead_code)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nd_process::{Command, Limits, Spawner, StderrKind, StderrLimits, StderrLine, StderrLog};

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
        timeout: Duration::from_secs(20),
        max_output: 1 << 20,
    }
}

pub async fn output(spawner: &Spawner, command: Command) -> String {
    let out = spawner.run(command, limits()).await.unwrap();
    assert!(out.ended.success(), "{}", out.ended);
    String::from_utf8(out.stdout).unwrap()
}

/// Running, or a zombie that nobody reaped.
pub fn exists(pid: i32) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}

/// Running: an orphan that another process has yet to reap does not count.
pub fn alive(pid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|s| !s.rsplit(") ").next().unwrap_or("").starts_with('Z'))
}

pub async fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The pids that a script wrote into a file, once there are `count`.
pub async fn pids(path: &std::path::Path, count: usize) -> Vec<i32> {
    let read = || -> Vec<i32> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .split_whitespace()
            .filter_map(|p| p.parse().ok())
            .collect()
    };
    wait_until("pids", || read().len() >= count).await;
    read()
}
