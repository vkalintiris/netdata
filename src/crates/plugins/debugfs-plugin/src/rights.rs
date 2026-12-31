// SPDX-License-Identifier: GPL-3.0-or-later
//! Whether the process has what it takes to read debugfs.

const CAP_DAC_READ_SEARCH: u32 = 2;

/// Root, or the capability to read any file.
pub fn has_them() -> bool {
    nix::unistd::getuid().is_root()
        || nix::unistd::geteuid().is_root()
        || std::fs::read_to_string("/proc/self/status")
            .is_ok_and(|status| is_effective(&status, CAP_DAC_READ_SEARCH))
}

fn is_effective(status: &str, capability: u32) -> bool {
    status
        .lines()
        .find_map(|line| line.strip_prefix("CapEff:"))
        .and_then(|set| u64::from_str_radix(set.trim(), 16).ok())
        .is_some_and(|set| set & (1 << capability) != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_effective_set_is_read() {
        let status = "CapPrm:\t0000000000000004\nCapEff:\t0000000040000000\n";
        assert!(is_effective(status, 30));
        assert!(!is_effective(status, CAP_DAC_READ_SEARCH));
        assert!(is_effective(
            "CapEff:\t000001ffffffffff\n",
            CAP_DAC_READ_SEARCH
        ));
        assert!(!is_effective("", CAP_DAC_READ_SEARCH));
    }
}
