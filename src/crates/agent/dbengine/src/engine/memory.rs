// SPDX-License-Identifier: GPL-3.0-or-later
//! The memory that this process can still take.

#[cfg(target_os = "linux")]
use std::fs;

/// Bytes, or `None` when the system does not say. In a container with a limit, what is left of the limit.
#[cfg(target_os = "linux")]
pub fn available_memory() -> Option<u64> {
    let system = meminfo(&fs::read_to_string("/proc/meminfo").ok()?)?;
    Some(container_free().map_or(system, |left| left.min(system)))
}

#[cfg(target_os = "linux")]
fn meminfo(text: &str) -> Option<u64> {
    let line = text.lines().find_map(|l| l.strip_prefix("MemAvailable:"))?;
    let kib: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
    kib.checked_mul(1024)
}

/// Cgroup v2 as a container sees it: its own group is the root.
#[cfg(target_os = "linux")]
fn container_free() -> Option<u64> {
    let number = |name| -> Option<u64> {
        let text = fs::read_to_string(format!("/sys/fs/cgroup/{name}")).ok()?;
        text.trim().parse().ok()
    };
    let (max, current) = (number("memory.max")?, number("memory.current")?);
    // the file cache of the group is given back under pressure
    let cached = fs::read_to_string("/sys/fs/cgroup/memory.stat")
        .ok()
        .and_then(|text| {
            let line = text
                .lines()
                .find_map(|l| l.strip_prefix("inactive_file "))?;
            line.trim().parse().ok()
        })
        .unwrap_or(0);
    Some(max.saturating_sub(current.saturating_sub(cached)))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn reads_the_available_memory() {
        let text = "MemTotal:       64 kB\nMemFree:  1 kB\nMemAvailable:   32 kB\n";
        assert_eq!(meminfo(text), Some(32 * 1024));
        assert_eq!(meminfo("MemAvailable: x kB"), None);
        assert!(available_memory().is_some());
    }
}
