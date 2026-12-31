// SPDX-License-Identifier: GPL-3.0-or-later
//! Brings the processor time of the processes in line with that of the whole system.
//!
//! What a process did in an interval is only seen in the next look at it, and that of a child that ended all at once,
//! when its parent takes note. So processes together can seem to use more than the processors have. The charts then show
//! less for all, in the same proportion, and take first from what came of ended children.

use crate::counters::{Counters, Cpu, NANOSECONDS, Rate};

/// What the charts multiply rates with.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Shares {
    pub own: Share,
    pub children: Share,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Share {
    pub user: f64,
    pub system: f64,
    pub guest: f64,
    pub faults: f64,
}

impl Shares {
    /// Nothing is corrected.
    pub const WHOLE: Self = Self {
        own: Share::WHOLE,
        children: Share::WHOLE,
    };
}

impl Share {
    const WHOLE: Self = Self {
        user: 1.0,
        system: 1.0,
        guest: 1.0,
        faults: 1.0,
    };
}

/// Follows the processor time of the system.
#[derive(Debug, Default)]
pub struct Processors {
    last: Option<(Cpu, u64)>,
}

impl Processors {
    /// The time since the last call as a rate, of `ticks` that were read at `now` in microseconds. Zero at first.
    pub fn rate(&mut self, ticks: Cpu, now: u64, hz: u64, processors: u64) -> Cpu {
        let Some((before, then)) = self.last.replace((ticks, now)) else {
            return Cpu::default();
        };
        let rate = Rate::over(now.saturating_sub(then), hz).cpu(ticks.minus(before));
        let most = processors * NANOSECONDS;
        rate.min(Cpu {
            user: most,
            system: most,
            guest: most,
        })
    }
}

fn sum(cpu: Cpu) -> f64 {
    cpu.user as f64 + cpu.system as f64 + cpu.guest as f64
}

/// `system` is what all processors did, and `processes` what we saw processes do.
pub fn shares(system: Cpu, processes: &Counters) -> Shares {
    let (own, children) = (processes.own.cpu, processes.children.cpu);
    let without_guest = |cpu: Cpu| cpu.user as f64 + cpu.system as f64;
    let all = without_guest(system);

    let (own_share, children_share) = if sum(system) == 0.0 {
        (0.0, 0.0)
    } else if sum(system) > sum(own) + sum(children) {
        (1.0, 1.0)
    } else if all > without_guest(own) && without_guest(children) > 0.0 {
        (1.0, (all - without_guest(own)) / without_guest(children))
    } else if without_guest(own) > 0.0 {
        (all / without_guest(own), 0.0)
    } else {
        (0.0, 0.0)
    };

    let used = sum(own) > 0.0;
    let share = |share: f64, faults: f64| Share {
        user: share.min(1.0),
        system: share.min(1.0),
        guest: share.min(1.0),
        faults: faults.min(1.0),
    };
    Shares {
        // pages can be missed without a measurable time
        own: share(
            own_share,
            if used || sum(system) == 0.0 {
                own_share
            } else {
                1.0
            },
        ),
        children: share(children_share, children_share),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::counters::Effort;

    fn cpu(user: u64, system: u64) -> Cpu {
        Cpu {
            user,
            system,
            guest: 0,
        }
    }

    fn processes(own: Cpu, children: Cpu) -> Counters {
        let work = |cpu| Effort {
            cpu,
            ..Effort::default()
        };
        Counters {
            own: work(own),
            children: work(children),
            ..Counters::default()
        }
    }

    #[test]
    fn the_system_is_followed() {
        let mut system = Processors::default();
        assert_eq!(system.rate(cpu(100, 100), 1_000_000, 100, 2), cpu(0, 0));
        let half = NANOSECONDS / 2;
        assert_eq!(
            system.rate(cpu(150, 101), 2_000_000, 100, 2),
            cpu(half, half / 50)
        );
        // never more than there are processors
        assert_eq!(
            system.rate(cpu(9000, 101), 3_000_000, 100, 2).user,
            2 * NANOSECONDS
        );
    }

    #[test]
    fn nothing_is_taken_when_all_fits() {
        let shares = shares(cpu(100, 100), &processes(cpu(50, 50), cpu(20, 20)));
        assert_eq!((shares.own.user, shares.children.faults), (1.0, 1.0));
    }

    #[test]
    fn ended_children_give_first() {
        let found = shares(cpu(100, 100), &processes(cpu(50, 50), cpu(200, 200)));
        assert_eq!((found.own.user, found.children.user), (1.0, 0.25));
        let found = shares(cpu(100, 100), &processes(cpu(200, 200), cpu(200, 200)));
        assert_eq!((found.own.user, found.children.user), (0.5, 0.0));
        assert_eq!((found.own.faults, found.children.faults), (0.5, 0.0));
    }

    #[test]
    fn nothing_is_shown_before_the_second_look() {
        let found = shares(cpu(0, 0), &processes(cpu(200, 200), cpu(200, 200)));
        assert_eq!(found, Shares::default());
    }

    #[test]
    fn time_of_children_alone() {
        let found = shares(cpu(10, 0), &processes(cpu(0, 0), cpu(20, 0)));
        assert_eq!((found.own.faults, found.children.user), (1.0, 0.5));
    }
}
