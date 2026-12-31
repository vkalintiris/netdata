// SPDX-License-Identifier: GPL-3.0-or-later
//! Estimates the memory of processes with each shared page counted in part (option `--pss`).
//!
//! The kernel can divide shared pages by those that share them, but goes through all pages of a process for that. So in
//! each scan only a few processes are asked, and all of them in the time that the option gives. In between, the share
//! that the process had is applied to the memory it has now.

use std::{io, time::Duration};

use crate::{
    aside::{Aside, Reply},
    system::System,
    table::Table,
};

/// How long one answer may take. For a process with hundreds of gigabytes the kernel needs a while.
const PATIENCE: Duration = Duration::from_secs(1);
/// How long those of one scan may take. The processes that are left out have their turn later.
const ROUND: Duration = Duration::from_secs(2);

pub struct Sampler {
    memory: Aside<u32, io::Result<u64>>,
    /// In how many scans all processes are to be asked.
    scans: usize,
    /// Alternates between those that changed most and those that wait longest.
    by_change: bool,
}

impl Sampler {
    pub fn new(system: &impl System, seconds: u32, update_every: u32) -> Self {
        let read = system.proportional_memory_reader();
        let memory = Aside::new("P[appspss]", "the memory of processes", read);
        Self {
            memory: memory.with_time(PATIENCE, ROUND),
            scans: (seconds / update_every.max(1)).max(1) as usize,
            by_change: true,
        }
    }

    /// Asks for some processes. `scan` is the number of the scan that was just done.
    pub fn sample(&mut self, table: &mut Table, scan: u64) {
        self.memory.begin_round();
        let mut waiting: Vec<(u64, u64, usize)> = Vec::new();
        for (place, process) in table.iter_mut().enumerate() {
            let known = &mut process.proportion;
            known.silent = known.silent && self.memory.is_held_by(process.user);
            // who holds the thread that reads its arguments can hold this one as well
            if process.memory.shared > 0 && !process.mute && !known.silent {
                let change = process.memory.shared.abs_diff(known.shared);
                waiting.push((known.scan, change, place));
            }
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
        waiting.truncate(count);
        let question = |(_, _, place): &(u64, u64, usize)| {
            let process = table.at(*place)?;
            Some((process.user, process.id))
        };
        let questions = waiting.iter().filter_map(question).collect();
        for ((_, _, place), reply) in waiting.into_iter().zip(self.memory.ask(questions)) {
            let Some(process) = table
                .at_mut(place)
                .filter(|_| !matches!(reply, Reply::Unasked))
            else {
                continue;
            };
            process.proportion.scan = scan;
            process.proportion.shared = process.memory.shared;
            match reply {
                // without the right to ask it stays an estimate, and has its turn again
                Reply::Answer(Ok(bytes)) => {
                    process.proportion.bytes = bytes;
                    let ratio = bytes as f64 / process.memory.resident.max(1) as f64;
                    process.proportion.ratio = Some(ratio.clamp(0.0, 1.0));
                }
                Reply::Silent => process.proportion.silent = true,
                Reply::Answer(Err(_)) | Reply::Unasked => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use app_groups::AppGroups;

    use super::*;
    use crate::{scan::Scanner, system::fake::Fake};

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
        scanner.scan(&mut system, &AppGroups::parse("")).unwrap();
        let mut sampler = Sampler::new(&system, 3, 1);
        sampler.sample(&mut scanner.table, 1);
        assert_eq!(system.asked.lock().unwrap().len(), 9);
        let estimate = |scanner: &Scanner, id| {
            let process = scanner.table.get(id).unwrap();
            process.proportion.estimate(process.memory.resident)
        };
        assert_eq!(
            [1, 9, 10].map(|id| estimate(&scanner, id)),
            [250, 1000, 500]
        );

        // the one that changed is asked first, and in some scans all
        system.asked.lock().unwrap().clear();
        system.at(4).status.memory.shared = 900;
        system.at(4).status.memory.resident = 2000;
        for scan in 2..8 {
            scanner.scan(&mut system, &AppGroups::parse("")).unwrap();
            if scan == 2 {
                assert_eq!(estimate(&scanner, 4), 500);
            }
            sampler.sample(&mut scanner.table, scan);
        }
        assert_eq!(system.asked.lock().unwrap().len(), 18);
        assert!(system.asked.lock().unwrap()[..6].contains(&4));
        system.asked.lock().unwrap().sort_unstable();
        system.asked.lock().unwrap().dedup();
        assert_eq!(*system.asked.lock().unwrap(), [1, 2, 3, 4, 5, 6, 7, 8, 9]);
    }

    #[test]
    fn a_process_that_starts_a_program_for_ever_is_asked_once() {
        let starting = Arc::new(Mutex::new(()));
        let guard = starting.lock().unwrap();
        let mut system = Fake::default();
        for id in 1..=3 {
            let process = system.start(id, 0, "a");
            process.status.user = id;
            process.status.memory.resident = 1000;
            process.status.memory.shared = 100;
            process.proportional = Some(250);
        }
        system.at(2).starting = Some(starting.clone());
        let mut scanner = Scanner::new(None);
        let mut sampler = Sampler::new(&system, 1, 1);
        let ratio = |scanner: &Scanner, id| scanner.table.get(id).unwrap().proportion.ratio;
        for scan in 1..4 {
            scanner.scan(&mut system, &AppGroups::parse("")).unwrap();
            sampler.sample(&mut scanner.table, scan);
        }
        let asked = system
            .asked
            .lock()
            .unwrap()
            .iter()
            .filter(|id| **id == 2)
            .count();
        assert_eq!(asked, 1);
        assert_eq!(
            [1, 2, 3].map(|id| ratio(&scanner, id)),
            [Some(0.25), None, Some(0.25)]
        );

        drop(guard);
        for scan in 4.. {
            sampler.sample(&mut scanner.table, scan);
            if ratio(&scanner, 2).is_some() {
                break;
            }
        }
    }
}
