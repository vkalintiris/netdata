// SPDX-License-Identifier: GPL-3.0-or-later
//! Gathers [`Facts`] on Linux.

use std::fs::{self, File};
use std::io;
use std::os::fd::AsFd;
use std::os::unix::fs::MetadataExt;

use nix::sys::resource::{RLIM_INFINITY, Resource, getrlimit};
use nix::sys::statfs::{FsType, PROC_SUPER_MAGIC, SYSFS_MAGIC, statfs};
use nix::unistd::{Uid, User, gethostname};

use crate::{BuildPaths, Facts, HostFs, Memory};

/// What glibc gives threads when the stack is unlimited, on x86_64.
const UNLIMITED_STACK: u64 = 2 * 1024 * 1024;

fn read(path: &str) -> Option<String> {
    fs::read_to_string(path).ok()
}

/// The count of processors in a list such as `0-3,8`.
fn cpu_list(list: &str) -> Option<usize> {
    let mut count = 0usize;
    for range in list.trim().split(',').filter(|r| !r.is_empty()) {
        let (first, last) = range.split_once('-').unwrap_or((range, range));
        let first: usize = first.trim().parse().ok()?;
        let last: usize = last.trim().parse().ok()?;
        count = count
            .checked_add(last.checked_sub(first)?)?
            .checked_add(1)?;
    }
    (count > 0).then_some(count)
}

/// The number that follows `key`.
fn number_after(text: &str, key: &str) -> Option<u64> {
    let (_, rest) = text.split_once(key)?;
    rest.split_whitespace().next()?.parse().ok()
}

fn number_in(path: &str) -> Option<u64> {
    read(path)?.trim().parse().ok()
}

fn meminfo() -> Option<Memory> {
    let text = read("/proc/meminfo")?;
    Some(Memory {
        total: number_after(&text, "MemTotal:")? * 1024,
        available: number_after(&text, "MemAvailable:")? * 1024,
    })
}

fn cgroup(limit: &str, usage: &str, stat: &str, inactive_key: &str) -> Option<Memory> {
    // an unlimited cgroup v2 reads "max", which is no number
    let total = number_in(limit)?;
    let used = number_in(usage)?;
    let inactive = read(stat)
        .and_then(|s| number_after(&s, inactive_key))
        .unwrap_or(0);
    let available = total.checked_sub(used.saturating_sub(inactive))?;
    Some(Memory { total, available })
}

/// A cgroup counts only when it has less memory than the whole system.
pub fn memory() -> Option<Memory> {
    let system = meminfo()?;
    let v2 = cgroup(
        "/sys/fs/cgroup/memory.max",
        "/sys/fs/cgroup/memory.current",
        "/sys/fs/cgroup/memory.stat",
        "\ninactive_file ",
    );
    let v1 = cgroup(
        "/sys/fs/cgroup/memory/memory.limit_in_bytes",
        "/sys/fs/cgroup/memory/memory.usage_in_bytes",
        "/sys/fs/cgroup/memory/memory.stat",
        "total_inactive_file ",
    );
    let limited = [v2, v1]
        .into_iter()
        .flatten()
        .find(|cg| cg.available > 0 && cg.total <= system.total && cg.available < system.available);
    Some(limited.unwrap_or(system))
}

fn stderr_is_journal() -> bool {
    let Some(stream) = std::env::var("JOURNAL_STREAM").ok() else {
        return false;
    };
    let stat = io::stderr()
        .as_fd()
        .try_clone_to_owned()
        .and_then(|fd| File::from(fd).metadata());
    stat.is_ok_and(|m| stream == format!("{}:{}", m.dev(), m.ino()))
}

/// The facts of this process and machine. The stream role stays false: only the reader of stream.conf knows it.
pub fn gather(paths: BuildPaths) -> Facts {
    let uid = Uid::current();
    let system_cpus = read("/sys/devices/system/cpu/online")
        .and_then(|s| cpu_list(&s))
        .or_else(|| std::thread::available_parallelism().ok().map(Into::into))
        .unwrap_or(1);
    let cpuset_cpus = [
        "/sys/fs/cgroup/cpuset.cpus",
        "/sys/fs/cgroup/cpuset/cpuset.cpus",
    ]
    .iter()
    .find_map(|path| cpu_list(&read(path)?));
    let default_stack_size = match getrlimit(Resource::RLIMIT_STACK) {
        Ok((soft, _)) if soft != RLIM_INFINITY => soft,
        _ => UNLIMITED_STACK,
    };

    Facts {
        paths,
        system_cpus,
        cpuset_cpus,
        memory: memory(),
        default_stack_size,
        is_root: uid.is_root(),
        username: User::from_uid(uid)
            .ok()
            .flatten()
            .map(|u| u.name)
            .unwrap_or_default(),
        hostname: gethostname()
            .map(|h| h.to_string_lossy().into_owned())
            .unwrap_or_default(),
        log_level_env: std::env::var("NETDATA_LOG_LEVEL").ok(),
        stderr_is_journal: stderr_is_journal(),
        stream_parent: false,
        stream_child: false,
    }
}

/// The real filesystem.
#[derive(Clone, Copy, Debug, Default)]
pub struct LinuxHost;

fn mounted(path: &str, magic: FsType, kind: &str) -> Result<(), String> {
    match statfs(path) {
        Err(error) => Err(format!("path '{path}' failed to statfs(): {error}")),
        Ok(stat) if stat.filesystem_type() != magic => {
            Err(format!("path '{path}' type is not {kind}"))
        }
        Ok(_) => Ok(()),
    }
}

impl HostFs for LinuxHost {
    fn hostname_under(&self, prefix: &str) -> Result<Option<String>, String> {
        mounted(&format!("{prefix}/proc"), PROC_SUPER_MAGIC, "procfs")?;
        mounted(&format!("{prefix}/sys"), SYSFS_MAGIC, "sysfs")?;
        Ok(read(&format!("{prefix}/etc/hostname")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_machine_is_read() {
        let paths = BuildPaths {
            config: "/".into(),
            stock_config: "/".into(),
            stock_data: "/".into(),
            log: "/".into(),
            web: "/".into(),
            cache: "/".into(),
            varlib: "/".into(),
            plugins: "/".into(),
        };
        let facts = gather(paths);
        assert!(facts.system_cpus > 0);
        assert!(facts.memory.is_some_and(|m| m.available <= m.total));
        assert!(!facts.hostname.is_empty());
        assert!(LinuxHost.hostname_under("/").is_ok());
        assert!(LinuxHost.hostname_under("/nonexistent").is_err());
    }

    #[test]
    fn cpu_lists_are_counted() {
        for (list, expected) in [
            ("0-15\n", Some(16)),
            ("0,2-3", Some(3)),
            ("", None),
            ("3-1", None),
        ] {
            assert_eq!(cpu_list(list), expected, "{list:?}");
        }
    }
}
