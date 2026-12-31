// SPDX-License-Identifier: GPL-3.0-or-later
//! One process: what was read of it, and what follows from the last two readings.

use std::sync::Arc;

use crate::{
    counters::{Counters, Memory, Rate, Work},
    ebpf::Seen,
    files::Descriptors,
    identity::Identity,
    system::State,
    targets::TargetId,
};

/// The groups that a process is counted in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Membership {
    pub app: Option<TargetId>,
    /// `apps_groups.conf` names the process itself, so that it does not follow its parent.
    pub configured: bool,
    pub user: Option<TargetId>,
    pub group: Option<TargetId>,
}

/// The share of its resident memory that a process has to answer for, when the memory it shares is divided.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Proportion {
    /// The scan in which the kernel was asked last; zero if never.
    pub scan: u64,
    pub bytes: u64,
    /// None without an answer.
    pub ratio: Option<f64>,
    /// The shared memory that the process had then.
    pub shared: u64,
}

impl Proportion {
    /// Without an answer all of the memory counts.
    pub fn estimate(&self, resident: u64) -> u64 {
        self.ratio
            .map_or(resident, |ratio| (resident as f64 * ratio) as u64)
    }
}

/// Read less often than the rest, as it hardly changes.
#[derive(Clone, Copy, Debug, Default)]
pub struct FilesLimit {
    pub limit: Option<u64>,
    /// Microseconds; zero if it was never read.
    pub read_at: u64,
    /// The open files in percent of the limit.
    pub percent: f64,
}

/// What was counted for processes that ended, and that their parent will get from the kernel once more.
///
/// The kernel adds the counters of a child to those of its parent when the parent takes note of the end. Until the last
/// scan these were shown where the child was, and must not be shown again. The parent may have been read just before that
/// moment: what is not found in its counters now is expected in the next scan, and after that no more, since a parent can
/// also ignore its children.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Settlement {
    /// From the scan before.
    due: Work,
    new: Work,
}

impl Settlement {
    pub fn child_ended(&mut self, shown: Work) {
        self.new = self.new.plus(shown);
    }

    /// All that is still expected.
    pub fn open(&self) -> Work {
        self.due.plus(self.new)
    }

    /// The part of `grown` that was not shown yet.
    fn settle(&mut self, grown: Work) -> Work {
        if self.open() == Work::default() {
            return grown;
        }
        let grown = grown.minus(self.due.min(grown));
        let paid = self.new.min(grown);
        self.due = self.new.minus(paid);
        self.new = Work::default();
        grown.minus(paid)
    }
}

/// Kinds of failures that were logged, each only once for a process.
#[derive(Clone, Copy, Debug, Default)]
pub struct Logged {
    pub io: bool,
    pub files: bool,
    pub limits: bool,
    pub command_line: bool,
}

#[derive(Debug, Default)]
pub struct Process {
    pub id: u32,
    pub parent_id: u32,
    /// Where the parent is in the table, which is before this process.
    pub parent: Option<usize>,
    /// How many ancestors it has.
    pub depth: u32,

    pub identity: Arc<Identity>,
    /// It only starts others. See [`crate::groups`].
    pub manager: bool,
    /// Its name or arguments are new since this scan, so that it may belong elsewhere.
    pub renamed: bool,
    /// Who asks for its arguments waits for ever, so nobody asks again.
    pub mute: bool,
    /// There was no time to ask for its arguments.
    pub unasked: bool,
    pub kernel: bool,
    pub state: State,
    pub threads: u64,
    pub started: u64,
    /// In seconds.
    pub uptime: u64,
    pub user: u32,
    pub group: u32,
    pub memory: Memory,
    pub proportion: Proportion,

    /// The scan that saw it last, and the one that saw it first.
    pub scan: u64,
    pub first_scan: u64,
    /// Microseconds of the monotonic clock.
    pub read_at: u64,
    elapsed: u64,
    counted: Counters,
    /// What was counted since the scan before, as far as it is not shown yet.
    grown: Counters,
    pub settlement: Settlement,
    /// See [`crate::counters`] for the units.
    pub rates: Counters,

    pub descriptors: Descriptors,
    pub files_limit: FilesLimit,
    /// Microseconds. Before this its files are not looked at, since there were too many.
    pub files_from: u64,
    pub cgroup: Option<Arc<str>>,
    pub ebpf: Seen,
    pub member: Membership,
    pub logged: Logged,
}

impl Process {
    pub fn new(id: u32) -> Self {
        Self {
            id,
            ..Self::default()
        }
    }

    /// Takes the counters of this scan. `now` in microseconds; `interval` is the time between scans, which stands for the
    /// time before the first one of this process.
    pub fn count(&mut self, counted: Counters, now: u64, interval: u64) {
        self.elapsed = if self.read_at == 0 {
            interval
        } else {
            now.saturating_sub(self.read_at)
        };
        self.read_at = now;
        self.grown = counted.minus(self.counted);
        self.counted = counted;
    }

    /// The counters as last read.
    pub fn counted(&self) -> &Counters {
        &self.counted
    }

    /// All processor time and page faults of it and its descendants that charts have shown.
    pub fn shown(&self) -> Work {
        self.counted
            .own
            .plus(self.counted.children)
            .plus(self.settlement.open())
    }

    /// Makes the rates. To be done when it is known which children ended.
    pub fn rate(&mut self, ticks: u64) {
        self.grown.children = self.settlement.settle(self.grown.children);
        self.rates = Rate::over(self.elapsed, ticks).counters(&self.grown);
    }

    #[cfg(test)]
    pub fn grown(&self) -> &Counters {
        &self.grown
    }

    pub fn name(&self) -> &str {
        &self.identity.name
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::counters::{Cpu, DETAIL, Faults};

    fn work(user: u64, minor: u64) -> Work {
        Work {
            cpu: Cpu {
                user,
                ..Cpu::default()
            },
            faults: Faults { minor, major: 0 },
        }
    }

    #[test]
    fn what_a_child_showed_is_taken_from_what_the_parent_gets() {
        let mut settlement = Settlement::default();
        settlement.child_ended(work(100, 7));
        // the child did 5 ticks more after it was last read
        assert_eq!(settlement.settle(work(105, 7)), work(5, 0));
        assert_eq!(settlement.open(), Work::default());
        assert_eq!(settlement.settle(work(3, 1)), work(3, 1));
    }

    #[test]
    fn a_parent_that_was_read_too_early_settles_in_the_next_scan() {
        let mut settlement = Settlement::default();
        settlement.child_ended(work(100, 0));
        assert_eq!(settlement.settle(work(0, 0)), work(0, 0));
        assert_eq!(settlement.open(), work(100, 0));
        // another child ends meanwhile
        settlement.child_ended(work(10, 0));
        assert_eq!(settlement.settle(work(112, 0)), work(2, 0));
        assert_eq!(settlement.open(), Work::default());
    }

    #[test]
    fn a_parent_that_ignores_its_children_owes_nothing_for_long() {
        let mut settlement = Settlement::default();
        settlement.child_ended(work(100, 0));
        settlement.settle(work(0, 0));
        settlement.settle(work(0, 0));
        assert_eq!(settlement.settle(work(50, 0)), work(50, 0));
    }

    #[test]
    fn a_process_that_is_new_did_all_its_work_now() {
        let mut process = Process::new(1);
        let counted = Counters {
            own: work(50, 3),
            ..Counters::default()
        };
        process.count(counted, 5_000_000, 1_000_000);
        process.rate(100);
        assert_eq!(process.rates.own.cpu.user, 500_000_000);
        assert_eq!(process.rates.own.faults.minor, 3 * DETAIL);
        process.count(counted, 7_000_000, 1_000_000);
        process.rate(100);
        assert_eq!(process.rates, Counters::default());
    }
}
