// SPDX-License-Identifier: GPL-3.0-or-later
//! `[global]`: the options that are needed before the logger runs: the user, the threads and the host. The daemon reads
//! the others of the section.

use nd_text::sanitize;

use crate::{Config, Facts, HostFs};

const SECTION: &str = "global";

/// The most processors the daemon sizes its threads and caches for.
pub(crate) const CPUS_MAX: usize = 256;

const WORKER_THREADS_MIN: i64 = 16;
const WORKER_THREADS_MAX: i64 = 1024;
/// The size of a host name label, with its terminator.
const HOSTNAME_SIZE: usize = 257;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Threads {
    /// The stack of the daemon's threads, in bytes.
    pub stack_size: u64,
    /// The processors to size for; plugins get it as `NETDATA_CONF_CPUS`.
    pub cpus: usize,
    /// `libuv worker threads`; C exports it as `UV_THREADPOOL_SIZE`. It still bounds the Cloud query threads.
    pub worker_threads: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Host {
    /// The root of the host's filesystem; empty when the daemon runs on it.
    pub access_prefix: String,
    pub hostname: String,
}

pub fn run_as_user(config: &Config, facts: &Facts) -> String {
    let default = if facts.is_root {
        "netdata"
    } else {
        &facts.username
    };
    config.get(SECTION, "run as user", default)
}

/// The stack size, the processors and the worker threads.
pub(crate) fn threads(config: &Config, facts: &Facts) -> Threads {
    let stack_size = config.get_size_bytes(
        SECTION,
        "pthread stack size",
        facts.default_stack_size.max(1024 * 1024),
    );

    let cpus = facts.cpuset_cpus.unwrap_or(facts.system_cpus).min(CPUS_MAX);
    let cpus = config.get_number_range(SECTION, "cpu cores", cpus as i64, 1, CPUS_MAX as i64);
    let cpus = cpus as usize;

    let mut workers = cpus as i64 * 6;
    if let Some(memory) = facts.memory {
        let spare = (memory.total / 20).min(memory.available / 10);
        // a stack size of 0 gives no limit
        let fit = spare
            .checked_div(stack_size)
            .map_or(i64::MAX, |_| spare.div_ceil(stack_size) as i64);
        workers = workers.min(fit);
    }
    let workers = config.get_number_range(
        SECTION,
        "libuv worker threads",
        workers.clamp(WORKER_THREADS_MIN, WORKER_THREADS_MAX),
        WORKER_THREADS_MIN,
        WORKER_THREADS_MAX,
    );

    Threads {
        stack_size,
        cpus,
        worker_threads: workers as usize,
    }
}

/// `host access prefix` and `hostname`.
pub fn host(config: &Config, facts: &Facts, fs: &dyn HostFs) -> Host {
    let mut prefix = config.get(SECTION, "host access prefix", "");
    let mut from_host = None;
    if !prefix.is_empty() {
        match fs.hostname_under(&prefix) {
            Ok(name) => {
                tracing::info!("Using host prefix directory '{prefix}'");
                from_host = name.filter(|n| !n.trim().is_empty());
            }
            Err(reason) => {
                tracing::error!("Ignoring host prefix '{prefix}': {reason}");
                prefix.clear();
            }
        }
    }

    let name = from_host.as_deref().unwrap_or(&facts.hostname);
    let default = sanitize::label_value(name.trim(), HOSTNAME_SIZE);
    Host {
        access_prefix: prefix,
        hostname: config.get(SECTION, "hostname", &String::from_utf8_lossy(&default)),
    }
}
