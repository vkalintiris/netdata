// SPDX-License-Identifier: GPL-3.0-or-later
//! The process of the daemon.

use std::collections::HashMap;

use nd_sys::{ProcessMemory, Thread};

/// The kinds of threads. A thread belongs to one by the start of its name.
const PREFIXES: [(&str, &str); 23] = [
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
    ("CRASHES", "main"),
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

/// What the charts ask of the process. Tests make it up.
pub(crate) trait Source: Send {
    fn memory(&self) -> ProcessMemory;
    /// Open file descriptors.
    fn open_files(&self) -> Option<u64>;
    fn threads(&self, visit: &mut dyn FnMut(Thread<'_>));
}

/// The process of the daemon.
pub(crate) struct Own;

impl Source for Own {
    fn memory(&self) -> ProcessMemory {
        nd_sys::memory_of_process()
    }
    fn open_files(&self) -> Option<u64> {
        nd_sys::open_files()
    }
    fn threads(&self, visit: &mut dyn FnMut(Thread<'_>)) {
        nd_sys::threads(visit);
    }
}

/// Microseconds of processor since the start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Cpu {
    pub user: u64,
    pub system: u64,
}

pub(crate) struct Process {
    source: Box<dyn Source>,
    /// The time of each thread at the last look.
    threads: HashMap<u64, Cpu>,
    /// Totals of the kinds, which stay when their threads end.
    kinds: HashMap<&'static str, Cpu>,
}

impl Process {
    pub fn new(source: Box<dyn Source>) -> Self {
        Self {
            source,
            threads: HashMap::new(),
            kinds: HashMap::new(),
        }
    }

    pub fn memory(&self) -> ProcessMemory {
        self.source.memory()
    }

    pub fn open_files(&self) -> Option<u64> {
        self.source.open_files()
    }

    /// The processor time of each kind of thread.
    pub fn threads(&mut self) -> &HashMap<&'static str, Cpu> {
        let (threads, kinds) = (&self.threads, &mut self.kinds);
        let mut seen = HashMap::with_capacity(threads.len());
        self.source.threads(&mut |thread| {
            let now = Cpu {
                user: thread.user,
                system: thread.system,
            };
            let before = threads.get(&thread.id).copied().unwrap_or_default();
            // less time than before: another thread got the number
            let is_new = now.user < before.user || now.system < before.system;
            let before = if is_new { Cpu::default() } else { before };
            let total = kinds.entry(subsystem_of(thread.name)).or_default();
            total.user += now.user - before.user;
            total.system += now.system - before.system;
            seen.insert(thread.id, now);
        });
        // no thread at all: the system did not answer, and their time would count twice at its next answer
        if !seen.is_empty() {
            self.threads = seen;
        }
        &self.kinds
    }
}
