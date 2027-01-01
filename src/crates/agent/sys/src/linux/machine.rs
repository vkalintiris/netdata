// SPDX-License-Identifier: GPL-3.0-or-later
//! Processors, clocks and identity of the machine.

use std::fs;
use std::time::Duration;

use nix::sys::statfs::{FsType, PROC_SUPER_MAGIC, SYSFS_MAGIC, statfs};
use nix::time::{ClockId, clock_gettime};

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

fn cpus_in(path: &str) -> Option<usize> {
    cpu_list(&fs::read_to_string(path).ok()?)
}

/// The processors that the machine uses.
pub fn cpus() -> Option<usize> {
    cpus_in("/sys/devices/system/cpu/online")
}

/// The processors that the control group of a container may use.
pub fn cpuset() -> Option<usize> {
    [
        "/sys/fs/cgroup/cpuset.cpus",
        "/sys/fs/cgroup/cpuset/cpuset.cpus",
    ]
    .into_iter()
    .find_map(cpus_in)
}

/// Bytes of memory that the machine has, whatever a container may use of it.
pub fn physical_memory() -> u64 {
    nix::sys::sysinfo::sysinfo().map_or(0, |info| info.ram_total())
}

/// Files that are there while the machine goes down.
const SHUTDOWN_MARKERS: &[&str] = &["/etc/nologin", "/etc/halt", "/run/nologin"];

/// Whether the machine goes down. It reads the filesystem.
pub fn system_is_shutting_down() -> bool {
    crate::unix::machine::one_exists(SHUTDOWN_MARKERS)
}

/// How long the machine runs, without the time that it slept: the clock of `std::time::Instant`.
#[inline]
pub fn uptime_awake() -> Duration {
    clock_gettime(ClockId::CLOCK_MONOTONIC).map_or(Duration::ZERO, Into::into)
}

/// How long the machine runs, with the time that it slept.
#[inline]
pub fn since_boot() -> Duration {
    clock_gettime(ClockId::CLOCK_BOOTTIME).map_or(Duration::ZERO, Into::into)
}

/// The UUIDs of the machine as the system wrote them down, the best first. A file can hold no UUID.
pub fn machine_id() -> impl Iterator<Item = String> {
    ["/etc/machine-id", "/var/lib/dbus/machine-id"]
        .into_iter()
        .filter_map(|path| fs::read_to_string(path).ok())
        .map(|text| text.trim().to_owned())
}

/// The UUID of this boot. `None` when the kernel does not tell.
pub fn boot_id() -> Option<[u8; 16]> {
    let text = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let digits = text.trim().replace('-', "");
    let id = u128::from_str_radix(&digits, 16).ok()?;
    (digits.len() == 32).then(|| id.to_be_bytes())
}

fn mounted(path: &str, magic: FsType, kind: &str) -> Result<(), String> {
    match statfs(path) {
        Err(error) => Err(format!("path '{path}' failed to statfs(): {error}")),
        Ok(stat) if stat.filesystem_type() != magic => {
            Err(format!("path '{path}' type is not {kind}"))
        }
        Ok(_) => Ok(()),
    }
}

/// Whether the files of the host of a container are mounted below a directory, or why not.
pub fn check_host_prefix(prefix: &str) -> Result<(), String> {
    mounted(&format!("{prefix}/proc"), PROC_SUPER_MAGIC, "procfs")?;
    mounted(&format!("{prefix}/sys"), SYSFS_MAGIC, "sysfs")
}

/// Whether a device number is that of `/dev/null`.
pub fn is_null_device(device: u64) -> bool {
    device == libc::makedev(1, 3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_has_its_mounts() {
        assert_eq!(check_host_prefix(""), Ok(()));
        assert!(check_host_prefix("/nonexistent").is_err());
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
