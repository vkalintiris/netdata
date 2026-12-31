// SPDX-License-Identifier: GPL-3.0-or-later
//! What the kernel counts for a process, and how two readings of it become a rate.
//!
//! The same structures hold the counters as they were read and the rates made of them. A rate is a whole number of a
//! small unit, which the charts divide again: billionths of a processor for time, [`DETAIL`] of one for all else.
//!
//! To add a counter: write its field below in `counters!`, read it in `system/linux/parse.rs`, make its rate in
//! [`Rate::counters`], and show it in `charts/mod.rs` and `function/columns.rs`. A new structure needs a field in
//! [`Counters`] too, with its line in `plus` and `minus`; it is filled in `Reader::read` of `scan.rs`. All else, as the
//! sums of targets and what a scan adds, goes over all fields by itself.

/// The part of a rate of one that is not lost.
pub const DETAIL: u64 = 10_000;
pub const NANOSECONDS: u64 = 1_000_000_000;

/// Structures of only `u64`, on which one operation is done to all fields.
macro_rules! counters {
    ($($(#[$doc:meta])* $name:ident { $($(#[$field_doc:meta])* $field:ident),+ $(,)? })+) => {$(
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
        pub struct $name {
            $($(#[$field_doc])* pub $field: u64),+
        }

        #[allow(dead_code, reason = "not every structure needs all of them")]
        impl $name {
            pub fn zip(self, other: Self, with: impl Fn(u64, u64) -> u64) -> Self {
                Self { $($field: with(self.$field, other.$field)),+ }
            }

            pub fn plus(self, other: Self) -> Self {
                self.zip(other, u64::saturating_add)
            }

            /// Zero where it would be less.
            pub fn minus(self, other: Self) -> Self {
                self.zip(other, u64::saturating_sub)
            }

            pub fn min(self, other: Self) -> Self {
                self.zip(other, Ord::min)
            }
        }
    )+};
}

counters! {
    /// Processor time. The time of guests is not in that of the user.
    Cpu { user, system, guest }
    /// Pages that were not where the process looked for them; the major ones came from a disk.
    Faults { minor, major }
    Io {
        /// What the process asked for, also when no disk was needed.
        logical_read, logical_written,
        read_calls, write_calls,
        /// What went to and from disks.
        physical_read, physical_written,
    }
    /// How often a process gave up its processor, and how often it was taken away.
    Switches { voluntary, involuntary }
    /// In bytes.
    Memory { virtual_size, resident, shared, swap }
}

/// What the kernel adds to a parent when a child ends and is waited for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Effort {
    pub cpu: Cpu,
    pub faults: Faults,
}

impl Effort {
    pub fn plus(self, other: Self) -> Self {
        Self {
            cpu: self.cpu.plus(other.cpu),
            faults: self.faults.plus(other.faults),
        }
    }

    pub fn minus(self, other: Self) -> Self {
        Self {
            cpu: self.cpu.minus(other.cpu),
            faults: self.faults.minus(other.faults),
        }
    }

    pub fn min(self, other: Self) -> Self {
        Self {
            cpu: self.cpu.min(other.cpu),
            faults: self.faults.min(other.faults),
        }
    }
}

/// All that only grows while a process lives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub own: Effort,
    /// Of the children that ended, with all that these had of their children.
    pub children: Effort,
    pub io: Io,
    pub switches: Switches,
}

impl Counters {
    pub fn plus(self, other: Self) -> Self {
        Self {
            own: self.own.plus(other.own),
            children: self.children.plus(other.children),
            io: self.io.plus(other.io),
            switches: self.switches.plus(other.switches),
        }
    }

    pub fn minus(self, other: Self) -> Self {
        Self {
            own: self.own.minus(other.own),
            children: self.children.minus(other.children),
            io: self.io.minus(other.io),
            switches: self.switches.minus(other.switches),
        }
    }
}

/// Makes rates of what was counted in some time.
#[derive(Clone, Copy, Debug)]
pub struct Rate {
    ticks: f64,
    events: f64,
}

impl Rate {
    /// `microseconds` passed, on a system that counts processor time in 1/`hz` of a second.
    pub fn over(microseconds: u64, hz: u64) -> Self {
        let per_second = 1e6 / microseconds.max(1) as f64;
        Self {
            ticks: per_second * NANOSECONDS as f64 / hz.max(1) as f64,
            events: per_second * DETAIL as f64,
        }
    }

    pub fn cpu(self, ticks: Cpu) -> Cpu {
        // most processes did nothing since they were last seen
        if ticks == Cpu::default() {
            return ticks;
        }
        let rate = |count: u64| (count as f64 * self.ticks) as u64;
        Cpu {
            user: rate(ticks.user),
            system: rate(ticks.system),
            guest: rate(ticks.guest),
        }
    }

    fn event(self, count: u64) -> u64 {
        (count as f64 * self.events) as u64
    }

    fn work(self, work: Effort) -> Effort {
        Effort {
            cpu: self.cpu(work.cpu),
            faults: Faults {
                minor: self.event(work.faults.minor),
                major: self.event(work.faults.major),
            },
        }
    }

    fn io(self, io: Io) -> Io {
        if io == Io::default() {
            return io;
        }
        io.zip(io, |count, _| self.event(count))
    }

    /// `io` is the rate for [`Counters::io`], which are read at another time than the rest.
    pub fn counters(self, counted: &Counters, io: Self) -> Counters {
        Counters {
            own: self.work(counted.own),
            children: self.work(counted.children),
            switches: Switches {
                voluntary: self.event(counted.switches.voluntary),
                involuntary: self.event(counted.switches.involuntary),
            },
            io: io.io(counted.io),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_are_of_a_second() {
        let rate = Rate::over(500_000, 100);
        let cpu = rate.cpu(Cpu {
            user: 25,
            system: 50,
            guest: 0,
        });
        // 25 ticks of 10 ms in half a second are half a processor
        assert_eq!(cpu.user, NANOSECONDS / 2);
        assert_eq!(cpu.system, NANOSECONDS);
        assert_eq!(rate.event(3), 6 * DETAIL);
    }

    #[test]
    fn counters_never_go_below_zero() {
        let less = Cpu {
            user: 1,
            ..Cpu::default()
        };
        assert_eq!(Cpu::default().minus(less), Cpu::default());
    }

    #[test]
    fn huge_counters_do_not_overflow() {
        let rate = Rate::over(1, 100);
        assert_eq!(rate.event(u64::MAX), u64::MAX);
    }
}
