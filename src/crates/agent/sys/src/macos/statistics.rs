// SPDX-License-Identifier: GPL-3.0-or-later
//! What the collectors of processors, memory, swap and load read from the kernel.

// `libc` wants the crate `mach2` to be used instead, for the same declarations
#![allow(deprecated)]

use std::io;

use super::mach;
pub use crate::unix::bsd::load::load_average;
use crate::unix::bsd::sysctl::{self, kernel_structures};

kernel_structures!(libc::xsw_usage);

fn refused(what: &str) -> io::Error {
    io::Error::other(format!("the kernel does not give {what}"))
}

/// The time of all processors together since the boot, in ticks. The kernel counts in 32 bits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuTicks {
    pub user: u32,
    pub system: u32,
    pub idle: u32,
    pub nice: u32,
}

pub fn cpu_ticks() -> io::Result<CpuTicks> {
    let mut ticks = [0u32; libc::CPU_STATE_MAX as usize];
    let mut size = libc::HOST_CPU_LOAD_INFO_COUNT;
    // SAFETY: there is room for `size` numbers
    let result = unsafe {
        libc::host_statistics(
            mach::host(),
            libc::HOST_CPU_LOAD_INFO,
            ticks.as_mut_ptr().cast(),
            &raw mut size,
        )
    };
    if result != libc::KERN_SUCCESS {
        return Err(refused("the times of the processors"));
    }
    // in the order of the constants `CPU_STATE_*`
    let [user, system, idle, nice] = ticks;
    Ok(CpuTicks {
        user,
        system,
        idle,
        nice,
    })
}

/// The pages of the machine, and what happened to pages since the boot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pages {
    /// With the speculative ones.
    pub free: u64,
    pub active: u64,
    pub inactive: u64,
    pub wired: u64,
    pub throttled: u64,
    /// Those that the compressor occupies.
    pub compressor: u64,
    pub purgeable: u64,
    pub speculative: u64,
    pub faults: u64,
    pub copy_on_write: u64,
    pub pageins: u64,
    pub pageouts: u64,
    pub compressions: u64,
    pub decompressions: u64,
    pub zero_filled: u64,
    pub reactivations: u64,
    pub purges: u64,
    pub swapins: u64,
    pub swapouts: u64,
}

pub fn pages() -> io::Result<Pages> {
    let vm = mach::vm_statistics().ok_or_else(|| refused("the statistics of memory"))?;
    Ok(Pages {
        free: vm.free_count.into(),
        active: vm.active_count.into(),
        inactive: vm.inactive_count.into(),
        wired: vm.wire_count.into(),
        throttled: vm.throttled_count.into(),
        compressor: vm.compressor_page_count.into(),
        purgeable: vm.purgeable_count.into(),
        speculative: vm.speculative_count.into(),
        faults: vm.faults,
        copy_on_write: vm.cow_faults,
        pageins: vm.pageins,
        pageouts: vm.pageouts,
        compressions: vm.compressions,
        decompressions: vm.decompressions,
        zero_filled: vm.zero_fill_count,
        reactivations: vm.reactivations,
        purges: vm.purges,
        swapins: vm.swapins,
        swapouts: vm.swapouts,
    })
}

/// The swap files, in bytes. macOS makes them when it needs them, so there can be none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SwapUsage {
    pub free: u64,
    pub used: u64,
}

pub fn swap_usage() -> io::Result<SwapUsage> {
    let usage: libc::xsw_usage = sysctl::structure(c"vm.swapusage")?;
    Ok(SwapUsage {
        free: usage.xsu_avail,
        used: usage.xsu_used,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kernel_answers() {
        assert!(cpu_ticks().is_ok_and(|ticks| ticks.user > 0 && ticks.idle > 0));
        let pages = pages().unwrap();
        assert!(pages.wired > 0 && pages.faults > 0);
        assert!(pages.free >= pages.speculative);
        assert!(load_average().is_ok());
        assert!(swap_usage().is_ok());
    }
}
