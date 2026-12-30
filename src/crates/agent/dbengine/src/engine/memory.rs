// SPDX-License-Identifier: GPL-3.0-or-later
//! The memory that this process can still take.

#[cfg(target_os = "linux")]
use std::{fs, path::Path};

#[cfg(target_os = "linux")]
const CGROUPS: &str = "/sys/fs/cgroup";

/// Bytes, or `None` when the system does not say. In a container with a limit, what is left of the limit.
#[cfg(target_os = "linux")]
pub(crate) fn available_memory() -> Option<u64> {
    let system = meminfo(&fs::read_to_string("/proc/meminfo").ok()?, "MemAvailable:")?;
    let group = cgroup(Path::new(CGROUPS));
    Some(group.map_or(system, |group| group.free().min(system)))
}

#[cfg(not(target_os = "linux"))]
pub fn available_memory() -> Option<u64> {
    None
}

/// What the daemon leaves free by default: a tenth of the memory, at most 5 GiB. 0 when the system does not say.
pub fn default_protection() -> u64 {
    total_memory().map_or(0, protection_of)
}

fn protection_of(total: u64) -> u64 {
    (total / 10).min(5 << 30)
}

#[cfg(target_os = "linux")]
fn total_memory() -> Option<u64> {
    let system = meminfo(&fs::read_to_string("/proc/meminfo").ok()?, "MemTotal:")?;
    let group = cgroup(Path::new(CGROUPS));
    Some(group.map_or(system, |group| group.limit.min(system)))
}

#[cfg(not(target_os = "linux"))]
fn total_memory() -> Option<u64> {
    None
}

#[cfg(target_os = "linux")]
fn meminfo(text: &str, name: &str) -> Option<u64> {
    let line = text.lines().find_map(|l| l.strip_prefix(name))?;
    let kib: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
    kib.checked_mul(1024)
}

/// What limits the memory of the group, in bytes.
#[cfg(target_os = "linux")]
#[derive(Debug, PartialEq, Eq)]
struct Group {
    limit: u64,
    used: u64,
    /// The file cache, which is given back under pressure.
    cached: u64,
}

#[cfg(target_os = "linux")]
impl Group {
    fn free(&self) -> u64 {
        self.limit
            .saturating_sub(self.used.saturating_sub(self.cached))
    }
}

/// The group as a container sees it, its own one at the root: cgroup v2, else v1. `None` without a limit, which v2
/// says as `max` and v1 as a number beyond any memory. The same rules as for the settings of the daemon.
#[cfg(target_os = "linux")]
fn cgroup(root: &Path) -> Option<Group> {
    let read = |dir: &Path, limit: &str, used: &str, inactive: &str| {
        let number = |name: &str| -> Option<u64> {
            fs::read_to_string(dir.join(name)).ok()?.trim().parse().ok()
        };
        let cached = fs::read_to_string(dir.join("memory.stat"))
            .ok()
            .and_then(|text| {
                let line = text.lines().find_map(|l| l.strip_prefix(inactive))?;
                line.trim().parse().ok()
            });
        Some(Group {
            limit: number(limit)?,
            used: number(used)?,
            cached: cached.unwrap_or(0),
        })
    };
    read(root, "memory.max", "memory.current", "inactive_file ").or_else(|| {
        // with the groups below it, as its usage is
        read(
            &root.join("memory"),
            "memory.limit_in_bytes",
            "memory.usage_in_bytes",
            "total_inactive_file ",
        )
    })
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn reads_the_available_memory() {
        let text = "MemTotal:       64 kB\nMemFree:  1 kB\nMemAvailable:   32 kB\n";
        assert_eq!(meminfo(text, "MemAvailable:"), Some(32 * 1024));
        assert_eq!(meminfo(text, "MemTotal:"), Some(64 * 1024));
        assert_eq!(meminfo("MemAvailable: x kB", "MemAvailable:"), None);
        assert!(available_memory().is_some());
    }

    fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        for (name, text) in files {
            let path = root.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        root
    }

    #[test]
    fn reads_the_limit_of_either_cgroup_version() {
        let group = |limit, used, cached| Group {
            limit,
            used,
            cached,
        };
        let v2 = tree(&[
            ("memory.max", "1000\n"),
            ("memory.current", "600\n"),
            ("memory.stat", "anon 1\ninactive_file 100\n"),
            // a group below has its own, which is not ours
            ("app/memory.max", "10\n"),
        ]);
        assert_eq!(cgroup(v2.path()), Some(group(1000, 600, 100)));
        assert_eq!(cgroup(v2.path()).unwrap().free(), 500);
        let v1 = tree(&[
            ("memory/memory.limit_in_bytes", "2000\n"),
            ("memory/memory.usage_in_bytes", "1500\n"),
            (
                "memory/memory.stat",
                "inactive_file 7\ntotal_inactive_file 300\n",
            ),
            ("memory/app/memory.limit_in_bytes", "10\n"),
        ]);
        assert_eq!(cgroup(v1.path()), Some(group(2000, 1500, 300)));
        // both mounted, and the memory controller is that of v1
        let hybrid = tree(&[
            ("cgroup.procs", "1\n"),
            ("memory/memory.limit_in_bytes", "9223372036854771712\n"),
            ("memory/memory.usage_in_bytes", "5\n"),
        ]);
        let unlimited = group(9_223_372_036_854_771_712, 5, 0);
        assert_eq!(cgroup(hybrid.path()), Some(unlimited));
        let none = tree(&[("memory.max", "max\n"), ("memory.current", "5\n")]);
        assert_eq!(cgroup(none.path()), None);
    }

    #[test]
    fn protects_a_tenth_of_the_memory() {
        assert_eq!(protection_of(20 << 30), 2 << 30);
        assert_eq!(protection_of(500 << 30), 5 << 30);
        let config = super::super::EngineConfig::new("cache", Vec::new());
        assert!((1..=5 << 30).contains(&config.memory_protection_bytes));
    }
}
