// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-alerts/src/schedule.rs at 5e09cda807. Changed: `Clocks` is public, the daemon gives it.
//! When the rules run. Their thread looks each second. The files can be loaded meanwhile, and the thread HEALTH can see first that
//! the computer slept.
use std::{
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicI64, AtomicU64, Ordering::SeqCst},
    },
    time::Duration,
};

/// The computer slept when its clock went on by so much more than its uptime.
const SLEPT_US: u64 = 10_000_000;
/// The thread looks so much after each full second. Most collectors have stored the values of that second by then, and no jitter of a
/// sleep moves a look into another second, where the rules of one second would have two runs or none.
const AFTER_SECOND_US: u64 = 250_000;
/// In place of the time of the next run.
const RUNS_NOW: i64 = -1;

/// How long to sleep before the next look, by the time of day in microseconds. Seconds that a long run took have no look.
pub(crate) fn until_next_look(time_of_day: u64) -> Duration {
    const SECOND_US: u64 = 1_000_000;

    let since_last = (time_of_day % SECOND_US + SECOND_US - AFTER_SECOND_US) % SECOND_US;
    Duration::from_micros(SECOND_US - since_last)
}

/// For what is due at the next look: the begin of the next second. A second from now can be after that look, if this one woke late.
pub(crate) fn next_second_ms(now_ms: i64) -> i64 {
    (now_ms.div_euclid(1000) + 1) * 1000
}

/// The two clocks, in microseconds.
#[derive(Clone, Copy, Debug)]
pub struct Clocks {
    /// Since 1970.
    pub time_of_day: u64,
    /// Never goes back, and stands still while the computer sleeps.
    pub uptime: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Look {
    /// No rule may run now.
    Wait,
    /// The rules that are due run.
    Go,
    /// The same, and they could not run for some time before.
    GoAgain,
}

pub(crate) struct Schedule {
    /// In milliseconds. Who loads files sets it to 0, and `RUNS_NOW` is there during a run, so that this is seen after it.
    next_ms: AtomicI64,
    /// A time of `Clocks::uptime`. 0: there is no pause.
    paused_until: AtomicU64,
    seen: Mutex<Option<Clocks>>,
}

impl Schedule {
    pub(crate) const fn new() -> Self {
        Self {
            next_ms: AtomicI64::new(0),
            paused_until: AtomicU64::new(0),
            seen: Mutex::new(None),
        }
    }

    /// There is something new, so all rules are looked at.
    pub(crate) fn run_soon(&self) {
        self.next_ms.store(0, SeqCst);
    }

    /// For some time there is no run, and it does not count.
    pub(crate) fn pause(&self, uptime: u64, seconds: i32) {
        let length = i64::from(seconds) * 1_000_000;
        let until = uptime.wrapping_add_signed(length);
        self.paused_until.store(until, SeqCst);
    }

    /// `pause`: how many seconds follow a sleep of the computer.
    pub(crate) fn look(&self, now: Clocks, are_all_disabled: bool, pause: i32) -> Look {
        let seen = self
            .seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(now);
        if let Some(seen) = seen {
            let awake = now.uptime.saturating_sub(seen.uptime);
            match now.time_of_day.checked_sub(seen.time_of_day) {
                // it went back, and the time of the next run may be far away
                None => self.run_soon(),
                // the nodes come back first, also when no pause is wanted: not in this second
                Some(passed) if passed > awake + SLEPT_US => self.pause(now.uptime + 1, pause),
                Some(_) => {}
            }
        }

        let until = self.paused_until.load(SeqCst);
        let change = |new| {
            let changed = self
                .paused_until
                .compare_exchange(until, new, SeqCst, SeqCst);
            changed.is_ok()
        };
        if are_all_disabled {
            // the time until they are allowed again does not count
            if until < now.uptime {
                change(now.uptime);
            }
            return Look::Wait;
        }
        match until {
            0 => Look::Go,
            // or there is another pause since then
            _ if now.uptime < until || !change(0) => Look::Wait,
            _ => Look::GoAgain,
        }
    }

    pub(crate) fn is_due(&self, now_ms: i64) -> bool {
        now_ms >= self.next_ms.load(SeqCst)
    }

    /// A run begins, unless there is a pause since the look. When HEALTH is the first to see that the computer slept, it pauses the
    /// rules and then its nodes. So who has read before this that nodes are away does not use it.
    pub(crate) fn begin(&self) -> bool {
        let goes = self.paused_until.load(SeqCst) == 0;
        if goes {
            self.next_ms.store(RUNS_NOW, SeqCst);
        }
        goes
    }

    /// The run ended, and the next one is at this time, unless files were loaded meanwhile.
    pub(crate) fn end(&self, next_ms: i64) {
        let _ = self
            .next_ms
            .compare_exchange(RUNS_NOW, next_ms, SeqCst, SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: u64 = 1_000_000;

    fn at(time_of_day: u64, uptime: u64) -> Clocks {
        Clocks {
            time_of_day: time_of_day * SECOND,
            uptime: uptime * SECOND,
        }
    }

    fn look(schedule: &Schedule, time_of_day: u64, uptime: u64) -> Look {
        schedule.look(at(time_of_day, uptime), false, 60)
    }

    #[test]
    fn what_is_soon_is_due_at_the_next_look() {
        let schedule = Schedule::new();
        for woke_ms in [10_250, 10_253, 10_999] {
            assert!(schedule.begin());
            schedule.end(next_second_ms(woke_ms));
            assert!(!schedule.is_due(10_999) && schedule.is_due(11_250));
        }
    }

    #[test]
    fn there_is_one_look_in_each_second() {
        let next = |time_of_day: u64| {
            time_of_day + u64::try_from(until_next_look(time_of_day).as_micros()).unwrap()
        };
        let looks = |start| [next(start), next(next(start)), next(next(next(start)))];
        let expected = [10_250_000, 11_250_000, 12_250_000];
        for start in [9_250_000, 9_999_999, 10_000_000, 10_249_999] {
            assert_eq!(looks(start), expected, "from {start}");
        }
        // a sleep takes a little longer, and a run some time
        assert_eq!(next(10_250_900), 11_250_000);
        assert_eq!(next(10_900_000), 11_250_000);
        assert_eq!(next(12_400_000), 13_250_000);
    }

    #[test]
    fn a_run_comes_at_its_time_or_after_new_files() {
        let schedule = Schedule::new();
        assert_eq!(look(&schedule, 1000, 10), Look::Go);
        assert!(schedule.is_due(1));
        assert!(schedule.begin());
        schedule.end(5000);
        assert!(!schedule.is_due(4999) && schedule.is_due(5000));
        schedule.run_soon();
        assert!(schedule.is_due(1));

        assert!(schedule.begin());
        schedule.run_soon();
        schedule.end(5000);
        assert!(schedule.is_due(1), "files that were loaded during a run");
    }

    #[test]
    fn a_clock_that_goes_back_does_not_wait_for_the_old_time() {
        let schedule = Schedule::new();
        assert_eq!(look(&schedule, 1000, 10), Look::Go);
        assert!(schedule.begin());
        schedule.end(1_060_000);
        assert_eq!(look(&schedule, 1001, 11), Look::Go);
        assert!(!schedule.is_due(1_001_000));
        assert_eq!(look(&schedule, 500, 12), Look::Go);
        assert!(schedule.is_due(500_000));
    }

    #[test]
    fn a_sleep_pauses() {
        let schedule = Schedule::new();
        assert_eq!(look(&schedule, 1000, 10), Look::Go);
        assert_eq!(look(&schedule, 1011, 11), Look::Go, "ten seconds are none");
        assert_eq!(look(&schedule, 1023, 12), Look::Wait);
        assert!(!schedule.begin());
        assert_eq!(look(&schedule, 1083, 72), Look::Wait);
        assert_eq!(look(&schedule, 1084, 73), Look::GoAgain);
        assert_eq!(look(&schedule, 1085, 74), Look::Go);
        assert!(schedule.begin());
    }

    #[test]
    fn a_sleep_without_a_pause_lets_one_look_wait() {
        let schedule = Schedule::new();
        assert_eq!(look(&schedule, 1000, 10), Look::Go);
        assert_eq!(schedule.look(at(2000, 11), false, 0), Look::Wait);
        assert_eq!(schedule.look(at(2001, 12), false, 0), Look::GoAgain);
    }

    #[test]
    fn the_time_with_all_alerts_off_does_not_count() {
        let schedule = Schedule::new();
        assert_eq!(look(&schedule, 1000, 10), Look::Go);
        assert_eq!(schedule.look(at(1001, 11), true, 60), Look::Wait);
        assert_eq!(schedule.look(at(1002, 12), true, 60), Look::Wait);
        assert_eq!(look(&schedule, 1003, 13), Look::GoAgain);

        // a pause that is longer goes on
        schedule.pause(20 * SECOND, 60);
        assert_eq!(schedule.look(at(1011, 21), true, 60), Look::Wait);
        assert_eq!(look(&schedule, 1012, 22), Look::Wait);
        assert_eq!(look(&schedule, 1070, 80), Look::GoAgain);
    }

    #[test]
    fn a_pause_can_come_between_the_look_and_the_run() {
        let schedule = Schedule::new();
        assert_eq!(look(&schedule, 1000, 10), Look::Go);
        schedule.pause(10 * SECOND, 60);
        assert!(!schedule.begin());
        assert!(schedule.is_due(1));
    }
}
