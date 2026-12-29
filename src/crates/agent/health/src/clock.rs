// SPDX-License-Identifier: GPL-3.0-or-later
use std::time::{Instant, SystemTime, UNIX_EPOCH};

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

/// The clocks at the last look, to see that the computer has slept.
#[derive(Default)]
pub(crate) struct Watch(Option<(u64, u64)>);

impl Watch {
    /// The time of day went on more than twice as far as the other clock.
    pub(crate) fn has_slept(&mut self, clock: &dyn Clock) -> bool {
        let now = (clock.realtime_us(), clock.monotonic_us());
        let Some(seen) = self.0.replace(now) else {
            return false;
        };
        // a clock that was set back says nothing
        let (Some(of_day), Some(awake)) = (now.0.checked_sub(seen.0), now.1.checked_sub(seen.1))
        else {
            return false;
        };
        of_day > awake.saturating_mul(2)
    }
}
