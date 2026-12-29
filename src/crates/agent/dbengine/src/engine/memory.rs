// SPDX-License-Identifier: GPL-3.0-or-later
//! The memory that this process can still take.

#[cfg(target_os = "linux")]
use std::fs;

/// Bytes, or `None` when the system does not say. In a container with a limit, what is left of the limit.
#[cfg(target_os = "linux")]
pub fn available_memory() -> Option<u64> {
    let system = meminfo(&fs::read_to_string("/proc/meminfo").ok()?, "MemAvailable:")?;
    Some(container_free().map_or(system, |left| left.min(system)))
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
    Some(cgroup_number("memory.max").map_or(system, |limit| limit.min(system)))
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

#[cfg(target_os = "linux")]
fn cgroup_number(name: &str) -> Option<u64> {
    let text = fs::read_to_string(format!("/sys/fs/cgroup/{name}")).ok()?;
    text.trim().parse().ok()
}

/// Cgroup v2 as a container sees it: its own group is the root.
#[cfg(target_os = "linux")]
fn container_free() -> Option<u64> {
    let max = cgroup_number("memory.max")?;
    let current = cgroup_number("memory.current")?;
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
        assert_eq!(meminfo(text, "MemAvailable:"), Some(32 * 1024));
        assert_eq!(meminfo(text, "MemTotal:"), Some(64 * 1024));
        assert_eq!(meminfo("MemAvailable: x kB", "MemAvailable:"), None);
        assert!(available_memory().is_some());
    }

    #[test]
    fn protects_a_tenth_of_the_memory() {
        assert_eq!(protection_of(20 << 30), 2 << 30);
        assert_eq!(protection_of(500 << 30), 5 << 30);
        let config = super::super::EngineConfig::new("cache", Vec::new());
        assert!((1..=5 << 30).contains(&config.memory_protection_bytes));
    }
}
