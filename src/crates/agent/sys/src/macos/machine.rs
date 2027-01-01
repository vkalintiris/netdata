// SPDX-License-Identifier: GPL-3.0-or-later
//! Memory, processors, clocks and identity of the machine.

use std::time::Duration;

use nix::time::{ClockId, clock_gettime};

use super::{mach, sysctl};
use crate::Memory;

/// The memory of the machine. Available is what can be had without compressing anything: free pages, those of files, and those
/// that programs have marked as not needed.
pub fn memory() -> Option<Memory> {
    let (total, page) = (physical_memory(), sysctl::number(c"hw.pagesize")?);
    let pages = mach::vm_statistics()?;
    let available = [
        pages.free_count,
        pages.external_page_count,
        pages.purgeable_count,
    ];
    let available: u64 = available.into_iter().map(u64::from).sum();
    (total > 0).then(|| Memory {
        total,
        // a page can be of two kinds
        available: available.saturating_mul(page).min(total),
    })
}

/// The memory that this process can still take: that of the machine, since there are no containers.
pub fn memory_in_reach() -> Option<Memory> {
    memory()
}

/// Bytes of memory that the machine has.
pub fn physical_memory() -> u64 {
    // not `hw.physmem`, which has 32 bits and is cut off
    sysctl::number(c"hw.memsize").unwrap_or(0)
}

/// The processors that the machine uses.
pub fn cpus() -> Option<usize> {
    usize::try_from(sysctl::number(c"hw.logicalcpu")?).ok()
}

/// The processors that a container may use: there are none.
pub fn cpuset() -> Option<usize> {
    None
}

/// How long the machine runs, with the time that it slept.
#[inline]
pub fn since_boot() -> Duration {
    clock_gettime(ClockId::CLOCK_MONOTONIC).map_or(Duration::ZERO, Into::into)
}

/// How long the machine runs, without the time that it slept: the clock of `std::time::Instant`. Never compare it with
/// [`since_boot`], but to see that it slept.
#[inline]
pub fn uptime_awake() -> Duration {
    clock_gettime(ClockId::from_raw(libc::CLOCK_UPTIME_RAW)).map_or(Duration::ZERO, Into::into)
}

/// Whether the machine goes down. It reads the filesystem. `shutdown` makes the file, and the value is that of the kernel.
pub fn system_is_shutting_down() -> bool {
    crate::unix::machine::one_exists(&["/etc/nologin"])
        || sysctl::number(c"kern.willshutdown").is_some_and(|value| value != 0)
}

/// The UUID of the machine, which IOKit calls `IOPlatformUUID`.
pub fn machine_id() -> impl Iterator<Item = String> {
    std::iter::once_with(hardware_uuid).flatten()
}

pub(super) fn hardware_uuid() -> Option<String> {
    let mut id = [0u8; 16];
    // it is known long before any program starts
    let patience = libc::timespec {
        tv_sec: 1,
        tv_nsec: 0,
    };
    // SAFETY: there is room for the 16 bytes of a UUID
    if unsafe { libc::gethostuuid(id.as_mut_ptr(), &raw const patience) } != 0 {
        return None;
    }
    let digits = format!("{:032x}", u128::from_be_bytes(id));
    let parts = [0..8, 8..12, 12..16, 16..20, 20..32].map(|part| digits.get(part));
    Some(parts.into_iter().flatten().collect::<Vec<_>>().join("-"))
}

/// The UUID of this boot.
pub fn boot_id() -> Option<[u8; 16]> {
    let digits = sysctl::text(c"kern.bootsessionuuid")?.replace('-', "");
    let id = u128::from_str_radix(&digits, 16).ok()?;
    (digits.len() == 32).then(|| id.to_be_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::macos::iokit;

    #[test]
    fn the_id_of_the_machine_is_that_of_iokit() {
        let platform = iokit::services(c"IOPlatformExpertDevice").unwrap();
        let uuid = platform[0].property("IOPlatformUUID").unwrap();
        let ours: Vec<String> = machine_id().collect();
        // not printed: it identifies this machine
        assert!(ours.len() == 1 && uuid.text().unwrap().eq_ignore_ascii_case(&ours[0]));
        assert!(boot_id().is_some_and(|id| id != [0; 16]));
    }

    #[test]
    fn the_clocks_differ_by_the_sleep() {
        let started: libc::timeval = sysctl::structure(c"kern.boottime").unwrap();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let by_the_wall = now
            .unwrap()
            .as_secs()
            .abs_diff(started.tv_sec.unsigned_abs());
        assert!(since_boot().as_secs().abs_diff(by_the_wall) <= 5);
        assert!(uptime_awake() <= since_boot());

        // the time of an `Instant` lies between those of two pairs of readings, however long the test waits for a processor
        let before = uptime_awake();
        let instant = std::time::Instant::now();
        let begun = uptime_awake();
        std::thread::sleep(Duration::from_millis(20));
        let done = uptime_awake();
        let elapsed = instant.elapsed();
        let after = uptime_awake();
        assert!(done - begun <= elapsed && elapsed <= after - before);
    }

    #[test]
    fn the_memory_is_that_of_the_kernel() {
        let memory = memory().unwrap();
        assert_eq!(memory.total, physical_memory());
        assert!(memory.total > u32::MAX.into() && memory.available > 1 << 20);
        assert!(!system_is_shutting_down());
    }
}
