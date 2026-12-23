// SPDX-License-Identifier: GPL-3.0-or-later

//! When the service looks for a new release by itself.
//!
//! It counts how much time has passed since the last attempt, and does not ask what time it is: the clock on the wall can
//! be wrong or jump. Only for the time that the system was off there is no other, and then a wrong one makes one
//! attempt come early, or later by no more than that time. Each system has times of its own, so a fleet does not come at
//! once.
//!
//! The record is written before an attempt, as if that had failed. So whatever ends the service, the next one goes on
//! with the pauses, and the registries do not get more requests.

use crate::history::Hold;
use crate::package::Timing;
use crate::status::uptime;
use nd_release::Version;
use serde::{Deserialize, Serialize};
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::time::{Duration, SystemTime};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    /// When the time was last counted.
    counted: Option<Clock>,
    /// Since the last attempt.
    waited: Duration,
    /// How long to wait between that and the next one.
    wait: Duration,
    /// How many attempts failed since the last that did not.
    failures: u32,
    /// None before the first look.
    need: Option<Need>,
    held: Option<Held>,
}

/// How much a system needs another release.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Need {
    /// It has none.
    First,
    /// The one that it has keeps failing: see [`crate::history::History::is_stuck`].
    Fix,
    Newer,
}

/// A release that is held back because it failed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Held {
    version: Version,
    created: u64,
    failures: u32,
    /// Since the last failure. Of the time between two starts of the system no more than a day counts, so a clock that
    /// is wrong after each of them does not bring the release back each time.
    waited: Duration,
}

impl Held {
    fn is_about(&self, hold: &Hold) -> bool {
        (self.version, self.created, self.failures) == (hold.version, hold.created, hold.failures)
    }
}

const DAY: Duration = Duration::from_secs(24 * 3600);

/// The clocks of a system at one moment.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Clock {
    /// Another one after each start of the system.
    boot: String,
    /// Since the start of the system, also while it slept. Nobody can set it.
    uptime: Duration,
    /// Since 1970.
    wall: Duration,
}

impl Clock {
    pub fn now() -> Self {
        let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id");
        Clock {
            boot: boot.unwrap_or_default().trim().to_owned(),
            uptime: uptime(),
            wall: SystemTime::UNIX_EPOCH.elapsed().unwrap_or_default(),
        }
    }

    fn since(&self, before: &Clock) -> Duration {
        if self.boot == before.boot && self.uptime >= before.uptime {
            return self.uptime - before.uptime;
        }
        // At least as long as this system runs.
        self.uptime.max(self.wall.saturating_sub(before.wall))
    }

    /// The same, with little trust in the clock on the wall.
    fn surely_since(&self, before: &Clock) -> Duration {
        if self.boot == before.boot {
            return self.since(before);
        }
        self.since(before).min(self.uptime.max(DAY))
    }
}

/// Between 0 and 1. Good enough to spread systems over time.
pub fn chance() -> f64 {
    // The keys come from the kernel, once for each thread, and then count up.
    let random = RandomState::new().build_hasher().finish();
    random as f64 / u64::MAX as f64
}

impl Schedule {
    /// Counts the time since the last call, but not while updates are off: when they are turned on for a fleet, all would
    /// be due.
    pub fn count(&mut self, now: Clock, updates: bool) {
        if let Some(before) = self.counted.replace(now.clone())
            && updates
        {
            self.waited = self.waited.saturating_add(now.since(&before));
            if let Some(held) = &mut self.held {
                held.waited = held.waited.saturating_add(now.surely_since(&before));
            }
        }
    }

    /// To be told after [`Schedule::count`] what is held back now.
    pub fn hold(&mut self, hold: Option<&Hold>) {
        let hold = hold.filter(|hold| hold.failures > 0);
        if !matches!((&self.held, hold), (Some(held), Some(hold)) if held.is_about(hold)) {
            self.held = hold.map(|hold| Held {
                version: hold.version,
                created: hold.created,
                failures: hold.failures,
                waited: Duration::ZERO,
            });
        }
    }

    /// How long until the service tries a release again that failed. None if it never does.
    pub fn held_left_at(&self, hold: &Hold, timing: &Timing, now: &Clock) -> Option<Duration> {
        let pause = match hold.failures {
            0 => return None,
            1 => timing.held,
            2 => timing.held * 7,
            _ => timing.held * 30,
        };
        let held = self.held.as_ref().filter(|held| held.is_about(hold));
        let since = self.counted.as_ref().map(|before| now.surely_since(before));
        let waited = held.map(|held| held.waited.saturating_add(since.unwrap_or_default()));
        Some(pause.saturating_sub(waited.unwrap_or_default()))
    }

    /// To be told before [`Schedule::left`].
    pub fn needs(&mut self, need: Need, timing: &Timing, chance: f64) {
        let before = self.need.replace(need);
        if before == Some(need) {
            return;
        }
        match (before, need) {
            // It may fail again soon, so the next attempt and the pauses stay as they are.
            (Some(Need::Fix), Need::Newer) => return,
            (Some(Need::Newer), Need::Fix) => {
                self.wait = self.left().min(self.pause(timing, chance));
            }
            _ => {
                self.failures = 0;
                self.wait = match need {
                    Need::First => Duration::ZERO,
                    Need::Fix => self.pause(timing, chance),
                    Need::Newer => timing.period.mul_f64(chance),
                };
            }
        }
        self.waited = Duration::ZERO;
    }

    /// How long until the next attempt.
    pub fn left(&self) -> Duration {
        self.wait.saturating_sub(self.waited)
    }

    /// After an attempt that failed.
    fn pause(&self, timing: &Timing, chance: f64) -> Duration {
        let (shortest, longest) = match self.need {
            Some(Need::First) => (timing.first_retry, timing.longest_first_retry),
            _ => (timing.retry, timing.period),
        };
        let pause = shortest.saturating_mul(2_u32.saturating_pow(self.failures));
        pause.min(longest).mul_f64(0.5 + chance)
    }

    /// Before an attempt. Until something else is known, it has failed.
    pub fn attempt(&mut self, timing: &Timing, chance: f64) {
        self.wait = self.pause(timing, chance);
        self.failures = self.failures.saturating_add(1);
        self.waited = Duration::ZERO;
    }

    /// To be told when the release that could not wait is there. The service can end before the next look, and another
    /// package after that would find its release waiting like one that was just looked for.
    pub fn has_first(&mut self) {
        if self.need == Some(Need::First) {
            self.need = Some(Need::Newer);
        }
    }

    pub fn succeeded(&mut self, timing: &Timing, chance: f64) {
        // As long as the release fails, a look that finds no other one has not helped.
        if self.need != Some(Need::Fix) {
            self.failures = 0;
            self.wait = timing.period.mul_f64(0.5 + chance);
        }
    }

    /// The time until the next attempt, for whoever only reads the record.
    pub fn left_at(&self, now: &Clock) -> Duration {
        let since = self.counted.as_ref().map(|before| now.since(before));
        self.left().saturating_sub(since.unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: Duration = Duration::from_secs(3600);
    const YEAR: Duration = Duration::from_secs(365 * 24 * 3600);

    fn clock(boot: &str, uptime: Duration, wall: Duration) -> Clock {
        Clock {
            boot: boot.into(),
            uptime,
            wall,
        }
    }

    /// One that has just looked for a release, and will again in a day.
    fn schedule(now: Clock) -> Schedule {
        let mut schedule = Schedule::default();
        let timing = Timing::default();
        schedule.count(now, true);
        schedule.needs(Need::Newer, &timing, 0.5);
        schedule.attempt(&timing, 0.5);
        schedule.succeeded(&timing, 0.5);
        assert_eq!(schedule.left(), DAY);
        schedule
    }

    #[test]
    fn a_clock_that_jumps_changes_nothing() {
        let mut schedule = schedule(clock("a", HOUR, 50 * YEAR));
        for (hours, wall) in [(1, 60 * YEAR), (2, Duration::ZERO), (3, 50 * YEAR)] {
            schedule.count(clock("a", HOUR * (hours + 1), wall), true);
            assert_eq!(schedule.left(), DAY - HOUR * hours);
        }
        schedule.count(clock("a", DAY * 2, Duration::ZERO), true);
        assert_eq!(schedule.left(), Duration::ZERO);
    }

    #[test]
    fn a_system_that_was_off_counts_that_time_once() {
        let before = schedule(clock("a", HOUR, 50 * YEAR));
        let after = |uptime, wall| {
            let mut schedule = before.clone();
            schedule.count(clock("b", uptime, wall), true);
            let left = schedule.left();
            assert_eq!(before.left_at(&clock("b", uptime, wall)), left);
            schedule.count(clock("b", uptime, wall), true);
            assert_eq!(schedule.left(), left);
            left
        };
        assert_eq!(after(HOUR, 50 * YEAR + 5 * HOUR), DAY - 5 * HOUR);
        // Its clock starts in 1970, until it has asked a server.
        assert_eq!(after(HOUR, HOUR), DAY - HOUR);
        assert_eq!(after(DAY * 2, HOUR), Duration::ZERO);
        // Or somewhere in the future: then it looks now, and not again.
        assert_eq!(after(HOUR, 60 * YEAR), Duration::ZERO);
        let mut schedule = before.clone();
        let timing = Timing::default();
        schedule.count(clock("b", HOUR, 60 * YEAR), true);
        schedule.attempt(&timing, 0.5);
        schedule.succeeded(&timing, 0.5);
        schedule.count(clock("b", HOUR * 2, 50 * YEAR), true);
        assert_eq!(schedule.left(), DAY - HOUR);
        schedule.count(clock("c", HOUR, 50 * YEAR + HOUR), true);
        assert_eq!(schedule.left(), DAY - HOUR * 2);
    }

    #[test]
    fn pauses_grow_and_end() {
        let timing = Timing::default();
        for (need, shortest, longest) in [
            (Need::First, timing.first_retry, timing.longest_first_retry),
            (Need::Newer, timing.retry, timing.period),
        ] {
            let mut schedule = Schedule::default();
            schedule.needs(need, &timing, 0.5);
            assert_eq!(schedule.left() == Duration::ZERO, need == Need::First);
            let mut expected = shortest;
            for _ in 0..100 {
                schedule.attempt(&timing, 0.5);
                assert_eq!(schedule.left(), expected);
                expected = (expected * 2).min(longest);
            }
            schedule.succeeded(&timing, 0.0);
            assert_eq!(schedule.left(), timing.period / 2);
            schedule.attempt(&timing, 0.0);
            assert_eq!(schedule.left(), shortest / 2);
        }
    }

    #[test]
    fn turning_updates_on_makes_nothing_due() {
        let mut schedule = schedule(clock("a", HOUR, YEAR));
        schedule.count(clock("a", YEAR, YEAR), false);
        schedule.count(clock("a", YEAR + HOUR, YEAR), true);
        assert_eq!(schedule.left(), DAY - HOUR);
    }

    #[test]
    fn a_release_that_came_or_went_starts_anew() {
        let timing = Timing::default();
        let mut schedule = schedule(clock("a", HOUR, YEAR));
        schedule.needs(Need::First, &timing, 0.5);
        assert_eq!(schedule.left(), Duration::ZERO);
        schedule.attempt(&timing, 0.5);
        schedule.needs(Need::First, &timing, 0.5);
        assert_eq!(schedule.left(), timing.first_retry);
        // Installed by an administrator: this system waits for its own time.
        schedule.needs(Need::Newer, &timing, 0.25);
        assert_eq!(schedule.left(), DAY / 4);
    }

    #[test]
    fn a_release_that_fails_makes_the_next_one_urgent() {
        let timing = Timing::default();
        // Of a release that an administrator installed, too.
        for mut schedule in [schedule(clock("a", HOUR, YEAR)), Schedule::default()] {
            schedule.count(clock("a", HOUR, YEAR), true);
            schedule.needs(Need::Fix, &timing, 0.25);
            assert_eq!(schedule.left(), timing.retry.mul_f64(0.75));
            // That there is nothing newer yet does not help.
            let mut expected = timing.retry;
            for _ in 0..20 {
                schedule.attempt(&timing, 0.5);
                schedule.succeeded(&timing, 0.5);
                assert_eq!(schedule.left(), expected);
                expected = (expected * 2).min(timing.period);
            }
        }

        // It works for a while, now and then. That neither delays the attempts nor adds any.
        let mut schedule = schedule(clock("a", HOUR, YEAR));
        schedule.needs(Need::Fix, &timing, 0.5);
        for minutes in 1..30 {
            let need = [Need::Newer, Need::Fix][minutes as usize % 2];
            schedule.needs(need, &timing, 0.5);
            schedule.count(clock("a", HOUR + HOUR / 60 * minutes, YEAR), true);
            assert_eq!(schedule.left(), HOUR / 60 * (30 - minutes));
        }
        schedule.attempt(&timing, 0.5);
        schedule.attempt(&timing, 0.5);
        schedule.needs(Need::Newer, &timing, 0.5);
        schedule.needs(Need::Fix, &timing, 0.5);
        assert_eq!(schedule.left(), timing.retry * 2);
        // After a look without an error, all is as usual.
        schedule.needs(Need::Newer, &timing, 0.5);
        schedule.attempt(&timing, 0.5);
        schedule.succeeded(&timing, 0.5);
        assert_eq!(schedule.left(), DAY);
    }

    #[test]
    fn a_release_that_failed_comes_back_later_each_time() {
        let timing = Timing::default();
        let hold = |failures| Hold {
            version: "v2.14.1".parse().unwrap(),
            created: 1,
            reason: "x".into(),
            failures,
        };
        let mut schedule = Schedule::default();
        let mut now = clock("a", HOUR, YEAR);
        schedule.count(now.clone(), true);
        for (failures, days) in [(1, 1), (2, 7), (3, 30), (4, 30)] {
            let hold = hold(failures);
            // Before the service has seen it, too.
            assert_eq!(
                schedule.held_left_at(&hold, &timing, &now),
                Some(DAY * days)
            );
            for passed in 0..days {
                schedule.hold(Some(&hold));
                let left = schedule.held_left_at(&hold, &timing, &now);
                assert_eq!(left, Some(DAY * (days - passed)));
                now.uptime += DAY;
                // A clock that jumps does not matter.
                now.wall = YEAR * (passed % 3);
                let left = schedule.held_left_at(&hold, &timing, &now);
                assert_eq!(left, Some(DAY * (days - passed - 1)));
                schedule.count(now.clone(), true);
            }
        }
        // An administrator left it.
        schedule.hold(Some(&hold(0)));
        assert_eq!(schedule.held_left_at(&hold(0), &timing, &now), None);

        // A clock that is wrong after each start of the system.
        schedule.hold(Some(&hold(3)));
        for start in 1..=30 {
            now = clock(&start.to_string(), HOUR, YEAR * (start * 7 % 50));
            schedule.count(now.clone(), true);
            let left = schedule.held_left_at(&hold(3), &timing, &now).unwrap();
            assert!(left >= DAY * (30 - start), "{start}");
        }
    }

    #[test]
    fn systems_differ() {
        let all: Vec<f64> = (0..1000).map(|_| chance()).collect();
        assert!(all.iter().all(|c| (0.0..=1.0).contains(c)));
        for tenth in 0..10 {
            let count = all
                .iter()
                .filter(|c| (**c * 10.0) as usize == tenth)
                .count();
            assert!((40..250).contains(&count), "{tenth}: {count}");
        }
    }
}
