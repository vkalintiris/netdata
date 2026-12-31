// SPDX-License-Identifier: GPL-3.0-or-later
//! The memory of the machine and of the control group of a container.

use std::fs;
use std::path::Path;

use crate::Memory;

const CGROUPS: &str = "/sys/fs/cgroup";

fn field(text: &str, name: &str) -> Option<u64> {
    let line = text.lines().find_map(|line| line.strip_prefix(name))?;
    line.split_whitespace().next()?.parse().ok()
}

fn machine() -> Option<Memory> {
    of_machine(&fs::read_to_string("/proc/meminfo").ok()?)
}

fn of_machine(meminfo: &str) -> Option<Memory> {
    let bytes = |name| field(meminfo, name)?.checked_mul(1024);
    Some(Memory {
        total: bytes("MemTotal:")?,
        available: bytes("MemAvailable:")?,
    })
}

/// What limits the memory of the group, in bytes.
#[derive(Debug, PartialEq, Eq)]
struct Group {
    limit: u64,
    used: u64,
    /// The file cache, which is given back under pressure.
    cached: u64,
}

impl Group {
    /// `None` without a limit, which v2 says as `max`, no number.
    fn read(dir: &Path, limit: &str, used: &str, cached: &str) -> Option<Self> {
        let number = |name: &str| -> Option<u64> {
            fs::read_to_string(dir.join(name)).ok()?.trim().parse().ok()
        };
        Some(Self {
            limit: number(limit)?,
            used: number(used)?,
            cached: fs::read_to_string(dir.join("memory.stat"))
                .ok()
                .and_then(|text| field(&text, cached))
                .unwrap_or(0),
        })
    }

    fn free(&self) -> u64 {
        self.limit
            .saturating_sub(self.used.saturating_sub(self.cached))
    }
}

/// The group as a container sees it, its own one at the root: that of cgroup v2, then that of v1, which says that there is no
/// limit with a number beyond any memory.
fn groups(root: &Path) -> impl Iterator<Item = Group> {
    let v2 = Group::read(root, "memory.max", "memory.current", "inactive_file ");
    let v1 = move || {
        // with the groups below it, as its usage is
        Group::read(
            &root.join("memory"),
            "memory.limit_in_bytes",
            "memory.usage_in_bytes",
            "total_inactive_file ",
        )
    };
    v2.into_iter().chain(std::iter::once_with(v1).flatten())
}

/// The memory of the machine, or that of a container which has less of it. A container that used up its limit does not
/// count: see [`memory_in_reach`].
pub fn memory() -> Option<Memory> {
    let machine = machine()?;
    let limited = groups(Path::new(CGROUPS))
        .map(|group| Memory {
            total: group.limit,
            available: group.free(),
        })
        .find(|group| {
            group.available > 0
                && group.total <= machine.total
                && group.available < machine.available
        });
    Some(limited.unwrap_or(machine))
}

/// The memory that this process can still take: never more than the limit of its container, also when nothing is left of it.
pub fn memory_in_reach() -> Option<Memory> {
    let machine = machine()?;
    let group = groups(Path::new(CGROUPS)).next();
    Some(group.map_or(machine, |group| Memory {
        total: group.limit.min(machine.total),
        available: group.free().min(machine.available),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_memory_of_the_machine() {
        let text = "MemTotal:       64 kB\nMemFree:  1 kB\nMemAvailable:   32 kB\n";
        let expected = Memory {
            total: 64 * 1024,
            available: 32 * 1024,
        };
        assert_eq!(of_machine(text), Some(expected));
        assert_eq!(of_machine("MemTotal: 5 kB\nMemAvailable: x kB"), None);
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
    fn the_limit_of_either_cgroup_version() {
        let first = |root: &tempfile::TempDir| groups(root.path()).next();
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
        assert_eq!(first(&v2), Some(group(1000, 600, 100)));
        assert_eq!(first(&v2).unwrap().free(), 500);
        let v1 = tree(&[
            ("memory/memory.limit_in_bytes", "2000\n"),
            ("memory/memory.usage_in_bytes", "1500\n"),
            (
                "memory/memory.stat",
                "inactive_file 7\ntotal_inactive_file 300\n",
            ),
            ("memory/app/memory.limit_in_bytes", "10\n"),
        ]);
        assert_eq!(first(&v1), Some(group(2000, 1500, 300)));
        // both mounted, and the memory controller is that of v1
        let hybrid = tree(&[
            ("cgroup.procs", "1\n"),
            ("memory/memory.limit_in_bytes", "9223372036854771712\n"),
            ("memory/memory.usage_in_bytes", "5\n"),
        ]);
        let unlimited = group(9_223_372_036_854_771_712, 5, 0);
        assert_eq!(first(&hybrid), Some(unlimited));
        let none = tree(&[("memory.max", "max\n"), ("memory.current", "5\n")]);
        assert_eq!(first(&none), None);
    }
}
