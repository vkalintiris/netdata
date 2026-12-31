// SPDX-License-Identifier: GPL-3.0-or-later
//! Memory, processors, clocks and identity of the machine.

use std::fs;
use std::os::unix::fs::MetadataExt;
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
    let value = sysctl::bytes(c"kern.boottime").ok()?;
    // SAFETY: the value is one `timeval`, which is two numbers
    let started = unsafe { sysctl::structures::<libc::timeval>(&value) }.next()?;
    let second = u64::try_from(started.tv_sec).ok().filter(|s| *s > 0)?;
    let mut id = [0; 16];
    let (_, half) = id.split_at_mut(8);
    half.copy_from_slice(&second.to_ne_bytes());
    Some(id)
}

/// Whether the files of the host can be below a directory, or why not. There is no file system to recognize them by.
pub fn check_host_prefix(prefix: &str) -> Result<(), String> {
    match fs::metadata(prefix) {
        Err(error) => Err(format!("path '{prefix}' failed to stat(): {error}")),
        Ok(file) if !file.is_dir() => Err(format!("path '{prefix}' is not a directory")),
        Ok(_) => Ok(()),
    }
}

/// Whether a device number is that of `/dev/null`, which differs from boot to boot.
pub fn is_null_device(device: u64) -> bool {
    fs::metadata("/dev/null").is_ok_and(|null| null.rdev() == device)
}
