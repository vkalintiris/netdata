// SPDX-License-Identifier: GPL-3.0-or-later
//! Estimates the memory of processes with each shared page counted in part (option `--pss`).
//!
//! The kernel can divide shared pages by those that share them, but goes through all pages of a process for that. So in
//! each scan only a few processes are asked, and all of them in the time that the option gives. In between, the share
//! that the process had is applied to the memory it has now.

use crate::{process::Process, system::System, table::Table};

pub struct Sampler {
    /// In how many scans all processes are to be asked.
    scans: usize,
    /// Alternates between those that changed most and those that wait longest.
    by_change: bool,
}

impl Sampler {
    pub fn new(seconds: u32, update_every: u32) -> Self {
        Self {
            scans: (seconds / update_every.max(1)).max(1) as usize,
            by_change: true,
        }
    }

    /// Asks for some processes. `scan` is the number of the scan that was just done.
    pub fn sample(&mut self, system: &mut impl System, table: &mut Table, scan: u64) {
        // who holds the thread that reads its arguments can hold us here as well
        let shares = |process: &Process| process.memory.shared > 0 && !process.mute;
        let mut waiting: Vec<(u64, u64, usize)> = Vec::new();
        for (place, process) in table.iter().enumerate().filter(|(_, p)| shares(p)) {
            let change = process.memory.shared.abs_diff(process.proportion.shared);
            waiting.push((process.proportion.scan, change, place));
        }
        // at first all are asked, so that the first charts do not show the memory without the division
        let count = if scan == 1 {
            waiting.len()
        } else {
            waiting.len().div_ceil(self.scans)
        };
        if self.by_change {
            waiting.sort_unstable_by_key(|(_, change, _)| std::cmp::Reverse(*change));
        } else {
            waiting.sort_unstable_by_key(|(scan, change, _)| (*scan, std::cmp::Reverse(*change)));
        }
        self.by_change = !self.by_change;
        for (_, _, place) in waiting.into_iter().take(count) {
            let Some(process) = table.at_mut(place) else {
                continue;
            };
            process.proportion.scan = scan;
            process.proportion.shared = process.memory.shared;
            // without the right to ask it stays an estimate, and has its turn again
            if let Ok(bytes) = system.proportional_memory(process.id) {
                process.proportion.bytes = bytes;
                let ratio = bytes as f64 / process.memory.resident.max(1) as f64;
                process.proportion.ratio = Some(ratio.clamp(0.0, 1.0));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{groups::Groups, scan::Scanner, system::fake::Fake};

    #[test]
    fn all_processes_have_their_turn() {
        let mut system = Fake::default();
        for id in 1..=9 {
            let process = system.start(id, 0, "a");
            process.status.memory.resident = 1000;
            process.status.memory.shared = u64::from(id) * 10;
            process.proportional = Some(250);
        }
        // it shares nothing
        system.start(10, 0, "b").status.memory.resident = 500;
        // we may not ask for it
        system.at(9).proportional = None;
        let mut scanner = Scanner::new(None);
        scanner.scan(&mut system, &Groups::parse("")).unwrap();
        let mut sampler = Sampler::new(3, 1);
        sampler.sample(&mut system, &mut scanner.table, 1);
        assert_eq!(system.asked.len(), 9);
        let estimate = |scanner: &Scanner, id| {
            let process = scanner.table.get(id).unwrap();
            process.proportion.estimate(process.memory.resident)
        };
        assert_eq!(
            [1, 9, 10].map(|id| estimate(&scanner, id)),
            [250, 1000, 500]
        );

        // the one that changed is asked first, and in some scans all
        system.asked.clear();
        system.at(4).status.memory.shared = 900;
        system.at(4).status.memory.resident = 2000;
        for scan in 2..8 {
            scanner.scan(&mut system, &Groups::parse("")).unwrap();
            if scan == 2 {
                assert_eq!(estimate(&scanner, 4), 500);
            }
            sampler.sample(&mut system, &mut scanner.table, scan);
        }
        assert_eq!(system.asked.len(), 18);
        assert!(system.asked[..6].contains(&4));
        system.asked.sort_unstable();
        system.asked.dedup();
        assert_eq!(system.asked, [1, 2, 3, 4, 5, 6, 7, 8, 9]);
    }
}
