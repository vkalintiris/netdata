// SPDX-License-Identifier: GPL-3.0-or-later
//! The flood protection: so many lines in each period, then one that says the rest is dropped.

use std::time::{Duration, Instant};

pub(super) struct Limit {
    logs: u64,
    period: Duration,
    since: Option<Instant>,
    count: u64,
}

#[derive(PartialEq, Eq, Debug)]
pub(super) enum Verdict {
    Pass,
    Drop,
    /// The first line that is dropped: log this instead.
    Announce(String),
}

impl Limit {
    pub(super) fn new(logs: u64, period: Duration) -> Self {
        Self {
            logs,
            period,
            since: None,
            count: 0,
        }
    }

    /// Zero lines or a zero period mean no limit.
    pub(super) fn from_environment(var: impl Fn(&str) -> Option<String>) -> Self {
        let number = |name, default| var(name).and_then(|v| v.parse().ok()).unwrap_or(default);
        Self::new(
            number("NETDATA_ERRORS_PER_PERIOD", 200),
            Duration::from_secs(number("NETDATA_ERRORS_THROTTLE_PERIOD", 1200)),
        )
    }

    pub(super) fn check(&mut self, now: Instant) -> Verdict {
        if self.logs == 0 || self.period.is_zero() {
            return Verdict::Pass;
        }
        match self.since {
            Some(since) if now.saturating_duration_since(since) <= self.period => self.count += 1,
            _ => {
                self.since = Some(now);
                self.count = 1;
            }
        }
        if self.count <= self.logs {
            Verdict::Pass
        } else if self.count == self.logs + 1 {
            Verdict::Announce(format!(
                "LOG FLOOD PROTECTION: more than {} logs in {} seconds. Preventing more logs from this process \
                 for the rest of the period.",
                self.logs,
                self.period.as_secs()
            ))
        } else {
            Verdict::Drop
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_period_lets_its_number_of_lines_pass() {
        let mut limit = Limit::new(2, Duration::from_secs(10));
        let start = Instant::now();
        assert_eq!(limit.check(start), Verdict::Pass);
        assert_eq!(limit.check(start), Verdict::Pass);
        assert!(matches!(limit.check(start), Verdict::Announce(_)));
        assert_eq!(limit.check(start), Verdict::Drop);
        assert_eq!(limit.check(start + Duration::from_secs(11)), Verdict::Pass);
    }

    #[test]
    fn zero_is_no_limit() {
        let mut limit = Limit::from_environment(|_| Some("0".to_owned()));
        assert_eq!(limit.check(Instant::now()), Verdict::Pass);
    }
}
