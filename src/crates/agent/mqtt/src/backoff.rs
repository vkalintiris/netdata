// SPDX-License-Identifier: GPL-3.0-or-later
//! The delay between connection attempts: truncated binary exponential backoff with jitter
//! (`aclk_tbeb_delay` in C).

use std::time::Duration;

/// Attempt counter of one reconnect loop. The first delay after creation or [`reset`](Self::reset)
/// is zero.
#[derive(Debug, Clone)]
pub struct Backoff {
    attempt: i32,
}

impl Default for Backoff {
    fn default() -> Self {
        Self { attempt: -1 }
    }
}

impl Backoff {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.attempt = -1;
    }

    /// Advances one attempt. `base`, `min_s` and `max_s` are what `/env` calls `base`,
    /// `minSeconds` and `maxSeconds`; without it C uses 2, 0 and 1024.
    pub fn next_delay(&mut self, base: u32, min_s: u64, max_s: u64) -> Duration {
        self.attempt = self.attempt.saturating_add(1);
        let mut random = [0u8; 4];
        // without entropy the delay only loses its jitter
        let _ = getrandom::fill(&mut random);
        Duration::from_millis(delay_ms(
            self.attempt,
            base,
            min_s,
            max_s,
            u32::from_ne_bytes(random),
        ))
    }
}

fn delay_ms(attempt: i32, base: u32, min_s: u64, max_s: u64, random: u32) -> u64 {
    if attempt <= 0 {
        return 0;
    }

    let max_ms = max_s.saturating_mul(1000);
    let min_ms = min_s.saturating_mul(1000).min(max_ms);

    let mut delay_s: u64 = 1;
    if base > 1 {
        let base = u64::from(base);
        for _ in 0..attempt - 1 {
            // the next step is above the maximum, and jitter only adds to it
            if delay_s > max_s / base {
                return max_ms;
            }
            delay_s *= base;
        }
    }

    let delay = delay_s.saturating_mul(1000);
    let jitter = u64::from(random) % (delay / 2).max(1000);
    // not `clamp`: the minimum is checked first, as C does
    let delay = delay.saturating_add(jitter);
    if delay <= min_ms {
        min_ms
    } else {
        delay.min(max_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // expected values are those of aclk_backoff_unittest() in aclk_util.c
    #[test]
    fn delays_match_c() {
        assert_eq!(delay_ms(0, 2, 0, 1024, 0), 0);
        let mut expected = 1000;
        for attempt in 1..=10 {
            assert_eq!(delay_ms(attempt, 2, 0, 1024, 0), expected);
            expected *= 2;
        }
        assert_eq!(delay_ms(11, 2, 0, 1024, 0), 1_024_000);
        assert_eq!(delay_ms(12, 2, 0, 1024, 0), 1_024_000);
        assert_eq!(delay_ms(i32::MAX, 2, 0, 1024, u32::MAX), 1_024_000);
        assert_eq!(delay_ms(11, 2, 0, 1200, 0), 1_024_000);
        assert_eq!(delay_ms(11, 2, 0, 1200, 200_000), 1_200_000);
        assert_eq!(delay_ms(12, 2, 0, 1200, 0), 1_200_000);
        assert_eq!(delay_ms(1, 2, 0, 1200, 999), 1999);
        assert_eq!(delay_ms(1, 2, 0, 1200, 1000), 1000);
        assert_eq!(delay_ms(10, 2, 0, 1200, 255_999), 767_999);
        assert_eq!(delay_ms(1, 2, 30, 1200, 0), 30_000);
        assert_eq!(delay_ms(1, 2, 5000, 1200, 0), 1_200_000);
        assert_eq!(delay_ms(30, 2, 5000, 1200, 0), 1_200_000);
        assert_eq!(delay_ms(100, 1, 0, 1200, 0), 1000);
        let huge = u64::MAX / 1000 + 1;
        assert_eq!(delay_ms(i32::MAX, 2, 0, huge, 0), u64::MAX);
        assert_eq!(delay_ms(1, 2, 0, huge, 0), 1000);
    }

    #[test]
    fn first_delay_after_reset_is_zero() {
        let mut backoff = Backoff::new();
        for _ in 0..2 {
            assert_eq!(backoff.next_delay(2, 0, 1024), Duration::ZERO);
            let step = backoff.next_delay(2, 0, 1024).as_millis();
            assert!((1000..2000).contains(&step));
            backoff.reset();
        }
    }
}
