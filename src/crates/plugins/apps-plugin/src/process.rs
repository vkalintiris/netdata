// SPDX-License-Identifier: GPL-3.0-or-later
//! One process: what was read of it, and what follows from the last two readings.

use std::sync::Arc;

use crate::{
    counters::{Counters, DETAIL, Effort, Io, Memory, Rate},
    ebpf::Seen,
    files::Descriptors,
    system::{State, Title},
    targets::TargetId,
};
use app_groups::Identity;

/// The targets that a process is counted in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Membership {
    pub app: Option<TargetId>,
    /// `apps_groups.conf` names the process itself, so that it does not follow its parent.
    pub configured: bool,
    pub user: Option<TargetId>,
    pub user_group: Option<TargetId>,
    pub service: Option<TargetId>,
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
    due: Effort,
    new: Effort,
}

impl Settlement {
    pub fn child_ended(&mut self, shown: Effort) {
        self.new = self.new.plus(shown);
    }

    /// All that is still expected.
    pub fn open(&self) -> Effort {
        self.due.plus(self.new)
    }

    /// The part of `grown` that was not shown yet.
    fn settle(&mut self, grown: Effort) -> Effort {
        if self.open() == Effort::default() {
            return grown;
        }
        let grown = grown.minus(self.due.min(grown));
        let paid = self.new.min(grown);
        self.due = self.new.minus(paid);
        self.new = Effort::default();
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

/// So many scans in a row the disk usage is a guess when no answer comes. Who is silent for longer is stuck and does nothing.
const GUESSES: u32 = 5;

#[derive(Debug, Default)]
pub struct Process {
    // which one it is
    pub id: u32,
    /// In ticks of the clock of [`System::uptime`](crate::system::System::uptime).
    pub started: u64,
    pub kernel: bool,
    /// The scan that saw it first, and the one that saw it last.
    pub first_scan: u64,
    pub scan: u64,

    // where it is in the tree
    pub parent_id: u32,
    /// Where the parent is in the table, which is before this process.
    pub parent: Option<usize>,
    /// How many ancestors it has.
    pub depth: u32,

    // its name, and what follows from it
    pub identity: Arc<Identity>,
    /// What people call it. The identity has the text of it that is shown.
    pub title: Option<Title>,
    /// See [`System::group_reader`](crate::system::System::group_reader).
    pub group: Option<Box<str>>,
    /// It only starts others. See `managers` in [`app_groups`].
    pub manager: bool,
    /// Its name or arguments are new since this scan, so that it may belong elsewhere.
    pub renamed: bool,
    /// What the kernel calls it since this scan. It has no name for that before its arguments were asked for.
    pub new_command: Option<Box<[u8]>>,
    /// Its arguments and the group of its program are to be read, and did not all come yet.
    pub arguments_wanted: bool,
    pub member: Membership,

    // what it is now
    pub state: State,
    pub threads: u64,
    /// In seconds.
    pub uptime: u64,
    pub user: u32,
    pub user_group: u32,
    pub cgroup: Option<Arc<str>>,
    pub memory: Memory,
    /// Open handles, where open files are not known apart from others.
    pub handles: u64,
    pub proportion: Proportion,

    // its counters, and the rates made of them
    /// Microseconds of the monotonic clock.
    pub read_at: u64,
    elapsed: u64,
    /// The counters of its disk usage were read before.
    io_known: bool,
    /// As `read_at` and `elapsed`, since these are read behind all others.
    io_read_at: u64,
    io_elapsed: u64,
    /// Scans in a row without an answer about it.
    io_missed: u32,
    counted: Counters,
    /// What was counted since the scan before, as far as it is not shown yet.
    grown: Counters,
    pub settlement: Settlement,
    /// See [`crate::counters`] for the units.
    pub rates: Counters,
    /// What the eBPF plugin counted.
    #[cfg_attr(
        any(windows, target_os = "macos"),
        allow(dead_code, reason = "there is none")
    )]
    pub ebpf: Seen,

    // its open files
    pub descriptors: Descriptors,
    pub files_limit: FilesLimit,
    /// Microseconds. Before this its files are not looked at, since there were too many.
    pub files_from: u64,

    pub logged: Logged,
}

impl Process {
    pub fn new(id: u32) -> Self {
        Self {
            id,
            ..Self::default()
        }
    }

    /// Takes the counters of this scan, but not those of [`Counters::io`]: see [`Self::count_io`]. `now` in microseconds;
    /// `interval` is the time between scans, which stands for the time before the first one of this process.
    pub fn count(&mut self, counted: Counters, now: u64, interval: u64) {
        self.elapsed = if self.read_at == 0 {
            interval
        } else {
            now.saturating_sub(self.read_at)
        };
        self.read_at = now;
        let counted = Counters {
            io: self.counted.io,
            ..counted
        };
        self.grown = counted.minus(self.counted);
        self.counted = counted;
    }

    /// Notes when the counters of [`Counters::io`] are read. In each scan, also when no answer comes.
    pub fn time_io(&mut self, now: u64, interval: u64) {
        self.io_elapsed = if self.io_read_at == 0 {
            interval
        } else {
            now.saturating_sub(self.io_read_at)
        };
        self.io_read_at = now;
    }

    /// The same for what is read after the rest.
    pub fn count_io(&mut self, counted: Io) {
        // what those that are older than this program did before the first answer is of no interval
        if self.io_known || self.first_scan > 1 {
            self.grown.io = counted.minus(self.counted.io);
        }
        self.io_known = true;
        self.io_missed = 0;
        // more is counted already when `guess_io` said too much: the next rates are less by that
        self.counted.io = counted.zip(self.counted.io, Ord::max);
    }

    /// In place of [`Self::count_io`] when no answer came: it goes on as before, and that counts as read. So the next answer
    /// shows only what differs from this, and the sum of all that was shown is right in the end.
    pub fn guess_io(&mut self) {
        self.io_missed += 1;
        if self.io_missed > GUESSES {
            return;
        }
        let seconds = self.io_elapsed as f64 / 1e6;
        let rates = self.rates.io;
        let guess = |rate: u64, _| (rate as f64 / DETAIL as f64 * seconds).round() as u64;
        self.grown.io = rates.zip(rates, guess);
        self.counted.io = self.counted.io.plus(self.grown.io);
    }

    /// All processor time and page faults of it and its descendants that charts have shown.
    pub fn shown(&self) -> Effort {
        self.counted
            .own
            .plus(self.counted.children)
            .plus(self.settlement.open())
    }

    /// Makes the rates. To be done when it is known which children ended.
    pub fn rate(&mut self, ticks: u64) {
        self.grown.children = self.settlement.settle(self.grown.children);
        let io = Rate::over(self.io_elapsed, ticks);
        self.rates = Rate::over(self.elapsed, ticks).counters(&self.grown, io);
    }

    #[cfg(test)]
    pub fn grown(&self) -> &Counters {
        &self.grown
    }

    /// The name of the service that runs in this process itself.
    pub fn service(&self) -> Option<&str> {
        let hosts = self.title.as_ref().is_some_and(|title| title.is_service);
        self.identity.title.as_deref().filter(|_| hosts)
    }

    pub fn name(&self) -> &str {
        &self.identity.name
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::counters::{Cpu, DETAIL, Faults};

    fn work(user: u64, minor: u64) -> Effort {
        Effort {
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
        assert_eq!(settlement.open(), Effort::default());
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
        assert_eq!(settlement.open(), Effort::default());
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

    #[test]
    fn a_guess_keeps_the_sum_right() {
        const SECOND: u64 = 1_000_000;
        let read = |physical_read| Io {
            physical_read,
            ..Io::default()
        };
        let mut process = Process::new(1);
        process.first_scan = 2;
        // what is read in each second, or None when there is no answer
        let mut shown = |second: u64, total: Option<u64>| {
            process.count(Counters::default(), second * SECOND, SECOND);
            process.time_io(second * SECOND, SECOND);
            match total {
                Some(total) => process.count_io(read(total)),
                None => process.guess_io(),
            }
            process.rate(100);
            process.rates.io.physical_read / DETAIL
        };
        assert_eq!(shown(1, Some(1000)), 1000);
        assert_eq!((shown(2, None), shown(3, None)), (1000, 1000));
        // it did more, then less than the guess
        assert_eq!(shown(4, Some(4500)), 1500);
        assert_eq!((shown(5, None), shown(6, None)), (1500, 1500));
        assert_eq!(shown(7, Some(7000)), 0);
        assert_eq!(shown(8, Some(8000)), 500);

        // one that is stuck does nothing, and then shows what is left
        let stuck: Vec<_> = (9..16).map(|second| shown(second, None)).collect();
        assert_eq!(stuck, [500, 500, 500, 500, 500, 0, 0]);
        assert_eq!(shown(16, Some(8000 + 5 * 500 + 300)), 300);
    }

    #[test]
    fn a_steady_writer_has_a_steady_rate() {
        let mut process = Process::new(1);
        process.first_scan = 2;
        // the scan comes once a second, and its reading of the disk usage so many milliseconds later
        for (second, later) in (1u64..).zip([5, 100, 20, 150, 0, 300]) {
            let (now, io_now) = (second * 1_000_000, (second * 1000 + later) * 1000);
            process.count(Counters::default(), now, 1_000_000);
            process.time_io(io_now, 1_000_000);
            process.count_io(Io {
                physical_written: io_now,
                ..Io::default()
            });
            process.rate(100);
            let rate = process.rates.io.physical_written / DETAIL;
            assert!(
                second == 1 || (999_999..=1_000_000).contains(&rate),
                "{rate}"
            );
        }
    }
}
