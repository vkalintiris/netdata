// SPDX-License-Identifier: GPL-3.0-or-later
//! Which processors to count on. Their numbers have holes when some are switched off.

use std::fs;
use std::path::Path;
use std::thread;

pub const ONLINE_FILE: &str = "/sys/devices/system/cpu/online";

/// The kernel's list format, such as `0-3,5`.
fn parse_list(text: &str) -> Option<Vec<u32>> {
    let mut cpus = Vec::new();
    for part in text.trim().split(',') {
        let (first, last) = part.split_once('-').unwrap_or((part, part));
        let first: u32 = first.parse().ok()?;
        let last: u32 = last.parse().ok()?;
        // Far above what the kernel supports, so that a broken file cannot exhaust the memory.
        if first > last || last >= 1 << 16 {
            return None;
        }
        cpus.extend(first..=last);
    }
    Some(cpus)
}

/// The processors that are online, when the kernel's list can be read.
pub fn listed(file: &Path) -> Option<Vec<u32>> {
    parse_list(&fs::read_to_string(file).ok()?)
}

/// The same. Without the list, as many as this process may use, counted from zero.
pub fn online(file: &Path) -> Vec<u32> {
    listed(file).unwrap_or_else(|| {
        let count = thread::available_parallelism().map_or(1, |count| count.get());
        (0..count as u32).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_of_the_kernel() {
        assert_eq!(parse_list("0\n"), Some(vec![0]));
        assert_eq!(parse_list("0-3\n"), Some(vec![0, 1, 2, 3]));
        assert_eq!(parse_list("0,2-3,7\n"), Some(vec![0, 2, 3, 7]));
        for broken in ["", "3-1", "0-4294967295", "a", "0,,2"] {
            assert_eq!(parse_list(broken), None, "{broken:?}");
        }
    }

    #[test]
    fn without_the_list_there_is_still_a_processor() {
        assert!(!online(Path::new("/nonexistent/online")).is_empty());
    }
}
