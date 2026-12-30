// SPDX-License-Identifier: GPL-3.0-or-later
//! What the modules ask the system: what `nix` wraps is here, the other calls are those of `nd-sys`.

use nix::unistd::{SysconfVar, sysconf};

pub(crate) use nd_sys::{ClockState, clock_state, semaphore_limits, semaphores_used};

/// Bytes of a page of memory.
pub(crate) fn page_size() -> u64 {
    sysconf(SysconfVar::PAGE_SIZE)
        .ok()
        .flatten()
        .and_then(|size| u64::try_from(size).ok())
        .unwrap_or(4096)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_page() {
        assert!(super::page_size().is_power_of_two());
    }
}
