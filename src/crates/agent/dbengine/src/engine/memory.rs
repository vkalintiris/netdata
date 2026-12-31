// SPDX-License-Identifier: GPL-3.0-or-later
//! The memory that this process can still take.

/// Bytes, or `None` when the system does not say. In a container with a limit, what is left of the limit.
pub(crate) fn available_memory() -> Option<u64> {
    Some(nd_sys::memory_in_reach()?.available)
}

/// What the daemon leaves free by default: a tenth of the memory, at most 5 GiB. 0 when the system does not say.
pub fn default_protection() -> u64 {
    nd_sys::memory_in_reach().map_or(0, |memory| protection_of(memory.total))
}

fn protection_of(total: u64) -> u64 {
    (total / 10).min(5 << 30)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_tells() {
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
