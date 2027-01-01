// SPDX-License-Identifier: GPL-3.0-or-later
//! Memory, processors, clocks and identity of the machine.

use std::fs;
use std::time::Duration;

use nix::time::{ClockId, clock_gettime};

use super::sysctl;
use crate::Memory;

/// The memory of the machine. Inactive pages count as available: they are given back when they are needed.
pub fn memory() -> Option<Memory> {
    let page = sysctl::number(c"hw.pagesize")?;
    let pages = sysctl::number;
    let available = pages(c"vm.stats.vm.v_free_count")? + pages(c"vm.stats.vm.v_inactive_count")?;
    Some(Memory {
        total: pages(c"vm.stats.vm.v_page_count")?.saturating_mul(page),
        available: available.saturating_mul(page),
    })
}

/// The memory that this process can still take: that of the machine, since a jail does not tell its limit.
pub fn memory_in_reach() -> Option<Memory> {
    memory()
}

/// Bytes of memory that the machine has.
pub fn physical_memory() -> u64 {
    sysctl::number(c"hw.physmem").unwrap_or(0)
}

/// The processors that the machine uses.
pub fn cpus() -> Option<usize> {
    usize::try_from(sysctl::number(c"kern.smp.cpus")?).ok()
}

/// The processors that a container may use: there are no control groups.
pub fn cpuset() -> Option<usize> {
    None
}

/// Files that are there while the machine goes down: `shutdown` makes this one before it tells `init`. The sysctl
/// `kern.shutdown` is only a node of settings and says nothing about it.
const SHUTDOWN_MARKERS: &[&str] = &["/var/run/nologin"];

/// Whether the machine goes down. It reads the filesystem.
pub fn system_is_shutting_down() -> bool {
    crate::unix::machine::one_exists(SHUTDOWN_MARKERS)
}

/// The clock of `std::time::Instant`, for what is compared with delays.
#[inline]
pub fn uptime_awake() -> Duration {
    clock_gettime(ClockId::CLOCK_MONOTONIC).map_or(Duration::ZERO, Into::into)
}

/// How long the machine runs.
#[inline]
pub fn since_boot() -> Duration {
    clock_gettime(ClockId::CLOCK_UPTIME).map_or(Duration::ZERO, Into::into)
}

/// The UUIDs of the machine as the system wrote them down, the best first. A file can hold no UUID.
pub fn machine_id() -> impl Iterator<Item = String> {
    let file = fs::read_to_string("/etc/hostid").ok();
    let kernel = std::iter::once_with(|| sysctl::text(c"kern.hostuuid"));
    file.into_iter()
        .map(|text| text.trim().to_owned())
        .chain(kernel.flatten())
}

/// An id made from the second in which the machine started, since the kernel has none. That second moves when the clock is
/// set: two ids of one boot can differ by a little.
///
/// Its first half is zero, which tells it from a UUID, and the second is the number.
pub fn boot_id() -> Option<[u8; 16]> {
    let started: libc::timeval = sysctl::structure(c"kern.boottime").ok()?;
    let second = u64::try_from(started.tv_sec).ok().filter(|s| *s > 0)?;
    let mut id = [0; 16];
    let (_, half) = id.split_at_mut(8);
    half.copy_from_slice(&second.to_ne_bytes());
    Some(id)
}
