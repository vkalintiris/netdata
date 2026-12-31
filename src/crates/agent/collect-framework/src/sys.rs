// SPDX-License-Identifier: GPL-3.0-or-later
use nix::unistd::{SysconfVar, sysconf};

/// Bytes of a page of memory.
pub fn page_size() -> u64 {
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
