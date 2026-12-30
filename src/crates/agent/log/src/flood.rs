// SPDX-License-Identifier: GPL-3.0-or-later
//! Flood protection of a source, and the once-in-a-while limit of a single call site.

use std::time::{Duration, Instant};

/// At most `logs` lines in every window of `period`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FloodLimit {
    pub(crate) logs: u32,
    pub(crate) period: u32,
}

impl Default for FloodLimit {
    fn default() -> Self {
        Self {
            logs: 1000,
            period: 60,
        }
    }
}

#[derive(Default)]
pub(crate) struct Window {
    started: Option<Instant>,
    count: u32,
    prevented: u32,
}

/// What to do with a line.
#[derive(PartialEq, Eq, Debug)]
pub(crate) struct Verdict {
    pub(crate) drop: bool,
    /// A message about the protection itself, to be logged now.
    pub(crate) notice: Option<String>,
}

impl Window {
    pub(crate) fn check(&mut self, limit: FloodLimit, program: &str, now: Instant) -> Verdict {
        let mut verdict = Verdict {
            drop: false,
            notice: None,
        };
        if limit.logs == 0 || limit.period == 0 {
            return verdict;
        }
        let period = Duration::from_secs(limit.period.into());
        let started = *self.started.get_or_insert(now);
        let elapsed = now.saturating_duration_since(started);
        self.count = self.count.saturating_add(1);

        if elapsed > period {
            if self.prevented != 0 {
                verdict.notice = Some(format!(
                    "LOG FLOOD PROTECTION: resuming logging (prevented {} logs in the last {} seconds).",
                    self.prevented, limit.period
                ));
            }
            *self = Self {
                started: Some(now),
                count: 1,
                prevented: 0,
            };
        } else if self.count > limit.logs {
            if self.prevented == 0 {
                verdict.notice = Some(format!(
                    "LOG FLOOD PROTECTION: too many logs ({} logs in {} seconds, threshold is set to {} logs in \
                     {} seconds). Preventing more logs from process '{program}' for {} seconds.",
                    self.count,
                    elapsed.as_secs(),
                    limit.logs,
                    limit.period,
                    (period - elapsed).as_secs()
                ));
            }
            self.prevented = self.prevented.saturating_add(1);
            verdict.drop = true;
        }
        verdict
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_drops_and_reports() {
        // the messages are those of the C daemon with "protection=3/2"
        let limit = FloodLimit { logs: 3, period: 2 };
        let start = Instant::now();
        let mut w = Window::default();
        for _ in 0..3 {
            let v = w.check(limit, "netdata", start);
            assert_eq!((v.drop, v.notice), (false, None));
        }
        let v = w.check(limit, "netdata", start);
        assert!(v.drop);
        assert_eq!(
            v.notice.as_deref(),
            Some(
                "LOG FLOOD PROTECTION: too many logs (4 logs in 0 seconds, threshold is set to 3 logs in 2 \
                 seconds). Preventing more logs from process 'netdata' for 2 seconds."
            )
        );
        for _ in 0..2 {
            let v = w.check(limit, "netdata", start);
            assert_eq!((v.drop, v.notice), (true, None));
        }
        let v = w.check(limit, "netdata", start + Duration::from_secs(3));
        assert!(!v.drop);
        assert_eq!(
            v.notice.as_deref(),
            Some(
                "LOG FLOOD PROTECTION: resuming logging (prevented 3 logs in the last 2 seconds)."
            )
        );
    }
}
