// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::health::lock;

/// The clocks of the alerts. Tests move them.
pub trait Clock: Send + Sync {
    /// The time of day in microseconds. It can go back.
    fn realtime_us(&self) -> u64;

    /// It never goes back, and stands still while the computer sleeps.
    fn monotonic_us(&self) -> u64;
}

/// The clocks of the computer.
pub struct SystemClock(Instant);

impl Default for SystemClock {
    fn default() -> Self {
        Self(Instant::now())
    }
}

impl Clock for SystemClock {
    fn realtime_us(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |time| time.as_micros() as u64)
    }

    fn monotonic_us(&self) -> u64 {
        self.0.elapsed().as_micros() as u64
    }
}

/// Slower than that the time of day is corrected all the time.
const SMALLEST_STEP_US: i64 = 5_000_000;

/// What the time of day did besides going on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Jump {
    /// It went on more than twice as far as the other clock: the computer has slept.
    pub(crate) has_slept: bool,
    /// So many seconds more than the other clock; negative if somebody set it back.
    pub(crate) step: i64,
}

/// The clocks at the last look.
#[derive(Default)]
pub(crate) struct Watch(Option<(u64, u64)>);

impl Watch {
    pub(crate) fn look(&mut self, clock: &dyn Clock) -> Jump {
        let now = (clock.realtime_us(), clock.monotonic_us());
        let Some(seen) = self.0.replace(now) else {
            return Jump::default();
        };
        let awake = now.1.saturating_sub(seen.1);
        let step = now.0.wrapping_sub(seen.0.saturating_add(awake)) as i64;
        Jump {
            has_slept: now.0.saturating_sub(seen.0) > awake.saturating_mul(2),
            step: if step.saturating_abs() < SMALLEST_STEP_US {
                0
            } else {
                step / 1_000_000
            },
        }
    }
}

/// The time by which the engine evaluates. It is the time of day as long as that is never set back, and does not go back with it:
/// otherwise all alerts would wait until the clock is there again.
///
/// So a clock that went ahead by mistake and is put right leaves the engine ahead: it was there. That does no harm, since only
/// differences count in the engine; the times of before are shown as they were.
#[derive(Default)]
pub(crate) struct EngineTime {
    ahead: AtomicI64,
    /// How often the clock was set back.
    steps_back: AtomicU64,
    /// The latest times when the engine went ahead with the clock, the oldest first.
    leaps: Mutex<Vec<Leap>>,
}

/// More of them are of no interest.
const MOST_LEAPS: usize = 16;

struct Leap {
    /// The time of the engine before.
    from: i64,
    seconds: i64,
    /// By so many of them the clock was set back later.
    undone: i64,
}

impl EngineTime {
    /// So many seconds it is ahead of the time of day.
    pub(crate) fn ahead(&self) -> i64 {
        self.ahead.load(Ordering::Relaxed)
    }

    pub(crate) fn steps_back(&self) -> u64 {
        self.steps_back.load(Ordering::Relaxed)
    }

    /// The time of day is `now`, after a step. Only the health thread calls it. A clock that is put right again takes the two
    /// together.
    pub(crate) fn follow(&self, step: i64, now: i64) {
        let old = self.ahead();
        let ahead = old.saturating_sub(step).max(0);
        let mut leaps = lock(&self.leaps);
        if step < 0 {
            let mut left = step.saturating_neg();
            for leap in leaps.iter_mut().rev() {
                let undone = left.min(leap.seconds - leap.undone);
                leap.undone += undone;
                left -= undone;
            }
            self.steps_back.fetch_add(1, Ordering::Relaxed);
        } else if step > old {
            if leaps.len() >= MOST_LEAPS {
                leaps.remove(0);
            }
            leaps.push(Leap {
                from: now.saturating_sub(step).saturating_add(old),
                seconds: step - old,
                undone: 0,
            });
        }
        self.ahead.store(ahead, Ordering::Relaxed);
    }

    /// The time of day of a time of the engine. 0 stays: it stands for never.
    pub(crate) fn time_of_day(&self, time: i64) -> i64 {
        let ahead = self.ahead();
        if time == 0 || ahead == 0 {
            return time;
        }
        let leaps = lock(&self.leaps);
        let later = leaps.iter().filter(|leap| leap.from >= time);
        let undone = later.fold(0, |sum: i64, leap| sum.saturating_add(leap.undone));
        time.saturating_sub(ahead.saturating_sub(undone))
    }

    /// The time of the engine for a time in the database.
    pub(crate) fn of_stored(&self, time: i64) -> i64 {
        if time == 0 {
            0
        } else {
            time.saturating_add(self.ahead())
        }
    }
}
