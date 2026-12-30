// SPDX-License-Identifier: GPL-3.0-or-later
//! The process of the daemon, from `/proc/self`.

use std::{collections::HashMap, fs, path::PathBuf};

/// The kinds of threads. A thread belongs to one by the start of its name.
const PREFIXES: [(&str, &str); 22] = [
    ("DBENGINE", "storage"),
    ("METASYNC", "metadata"),
    ("DYNCFG", "metadata"),
    ("TRAIN", "ml"),
    ("ML", "ml"),
    ("STREAM", "streaming"),
    ("REPLAY", "streaming"),
    ("HEALTH", "health"),
    ("CONTEXT", "contexts"),
    ("WEB", "web"),
    ("ACLK", "cloud"),
    ("P[", "collectors"),
    ("PROFILER", "collectors"),
    ("STATSD", "collectors"),
    ("WORKER", "runtime"),
    ("tokio-", "runtime"),
    ("PULSE", "pulse"),
    ("LOG[", "logging"),
    // the status file of a crash and the watch on a shutdown
    ("CRASHER", "main"),
    ("EXIT_WATCHER", "main"),
    ("CGDISCOVER", "collectors"),
    ("netdata", "main"),
];

/// All values that the label `subsystem` of `netdata.thread_cpu` can have.
pub const SUBSYSTEMS: [&str; 14] = [
    "storage",
    "metadata",
    "ml",
    "streaming",
    "health",
    "contexts",
    "web",
    "cloud",
    "collectors",
    "runtime",
    "pulse",
    "logging",
    "main",
    OTHER,
];
const OTHER: &str = "other";

/// Which kind a thread is, by its name. The kernel keeps 15 bytes of it.
pub fn subsystem_of(thread_name: &str) -> &'static str {
    PREFIXES
        .iter()
        .find(|(prefix, _)| thread_name.starts_with(prefix))
        .map_or(OTHER, |(_, subsystem)| subsystem)
}

/// Bytes and counts of `/proc/self/status`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Status {
    pub resident: Option<u64>,
    pub anonymous: Option<u64>,
    pub file: Option<u64>,
    pub shared: Option<u64>,
    pub swap: Option<u64>,
    pub threads: Option<u64>,
}

/// Microseconds of processor since the start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Cpu {
    pub user: u64,
    pub system: u64,
}

pub(crate) struct Process {
    root: PathBuf,
    /// Microseconds in a tick of the clock of `/proc`.
    tick_us: u64,
    /// The time of each thread at the last look.
    threads: HashMap<u32, Cpu>,
    /// Totals of the kinds, which stay when their threads end.
    kinds: HashMap<&'static str, Cpu>,
}

impl Process {
    pub fn new(root: PathBuf) -> Self {
        let ticks = nix::unistd::sysconf(nix::unistd::SysconfVar::CLK_TCK);
        let ticks = ticks.ok().flatten().and_then(|t| u64::try_from(t).ok());
        Self {
            root,
            tick_us: 1_000_000 / ticks.filter(|t| *t > 0).unwrap_or(100),
            threads: HashMap::new(),
            kinds: HashMap::new(),
        }
    }

    pub fn status(&self) -> Status {
        let text = fs::read_to_string(self.root.join("status")).unwrap_or_default();
        parse_status(&text)
    }

    /// Open file descriptors.
    pub fn open_files(&self) -> Option<u64> {
        // the listing itself has one
        let listed = fs::read_dir(self.root.join("fd")).ok()?.count() as u64;
        Some(listed.saturating_sub(1))
    }

    /// The processor time of each kind of thread.
    pub fn threads(&mut self) -> &HashMap<&'static str, Cpu> {
        let Ok(tasks) = fs::read_dir(self.root.join("task")) else {
            return &self.kinds;
        };
        let mut seen = HashMap::with_capacity(self.threads.len());
        for task in tasks.flatten() {
            let Some(id) = task
                .file_name()
                .to_str()
                .and_then(|n| n.parse::<u32>().ok())
            else {
                continue;
            };
            let Ok(stat) = fs::read_to_string(task.path().join("stat")) else {
                continue;
            };
            let Some((name, user, system)) = parse_stat(&stat) else {
                continue;
            };
            let now = Cpu {
                user: user.saturating_mul(self.tick_us),
                system: system.saturating_mul(self.tick_us),
            };
            let before = self.threads.get(&id).copied().unwrap_or_default();
            // less time than before: another thread got the number
            let is_new = now.user < before.user || now.system < before.system;
            let before = if is_new { Cpu::default() } else { before };
            let total = self.kinds.entry(subsystem_of(name)).or_default();
            total.user += now.user - before.user;
            total.system += now.system - before.system;
            seen.insert(id, now);
        }
        self.threads = seen;
        &self.kinds
    }
}

fn parse_status(text: &str) -> Status {
    let mut status = Status::default();
    for line in text.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let Some(value) = value.split_whitespace().next() else {
            continue;
        };
        let Ok(value) = value.parse::<u64>() else {
            continue;
        };
        let bytes = Some(value.saturating_mul(1024));
        match name {
            "VmRSS" => status.resident = bytes,
            "RssAnon" => status.anonymous = bytes,
            "RssFile" => status.file = bytes,
            "RssShmem" => status.shared = bytes,
            "VmSwap" => status.swap = bytes,
            "Threads" => status.threads = Some(value),
            _ => {}
        }
    }
    status
}

/// Name, user and system ticks of a `stat` file. The name may hold spaces and parentheses.
fn parse_stat(stat: &str) -> Option<(&str, u64, u64)> {
    let (head, tail) = stat.rsplit_once(')')?;
    let (_, name) = head.split_once('(')?;
    // the state is the first word here, and utime the twelfth
    let mut words = tail.split_whitespace().skip(11);
    let user = words.next()?.parse().ok()?;
    let system = words.next()?.parse().ok()?;
    Some((name, user, system))
}
