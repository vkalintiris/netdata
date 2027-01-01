// SPDX-License-Identifier: GPL-3.0-or-later
//! What the service manager of Windows is told, and when. It knows nothing of the system, so its tests run everywhere.
//!
//! A service only goes forward: start, running, stop, stopped. A request to stop can come during the start, which then goes
//! on to its end, and is the beginning of the stop for the service manager. Each report of work that goes on has a higher
//! number than the one before, with the time in which the next one is due.

use std::time::Duration;

/// The longest that a step of the start usually takes: a large database on a slow disk.
const START: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    Starting,
    Running,
    Stopping,
    Stopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report {
    pub state: State,
    pub checkpoint: u32,
    /// When to expect the next report.
    pub hint: Duration,
    /// Of a stopped service: 0, or an error of Windows.
    pub code: u32,
}

#[derive(Debug)]
pub struct Progress {
    state: State,
    checkpoint: u32,
}

impl Progress {
    /// A service that begins to start, and the first report.
    pub fn begin() -> (Self, Report) {
        let mut progress = Self {
            state: State::Starting,
            checkpoint: 0,
        };
        let report = progress.report(START);
        (progress, report)
    }

    fn report(&mut self, hint: Duration) -> Report {
        self.checkpoint = self.checkpoint.saturating_add(1);
        let is_pending = matches!(self.state, State::Starting | State::Stopping);
        Report {
            state: self.state,
            checkpoint: if is_pending { self.checkpoint } else { 0 },
            hint: if is_pending { hint } else { Duration::ZERO },
            code: 0,
        }
    }

    /// Another step of the start begins, maybe after a request to stop.
    pub fn step(&mut self) -> Option<Report> {
        matches!(self.state, State::Starting | State::Stopping).then(|| self.report(START))
    }

    pub fn ready(&mut self) -> Option<Report> {
        (self.state == State::Starting).then(|| {
            self.state = State::Running;
            self.report(Duration::ZERO)
        })
    }

    /// Somebody asked for the stop. The step of the start that runs now may have to end first.
    pub fn asked_to_stop(&mut self) -> Option<Report> {
        (self.state < State::Stopping).then(|| {
            self.state = State::Stopping;
            self.report(START)
        })
    }

    /// A step of the stop begins, which takes no longer than `limit`.
    pub fn stopping(&mut self, limit: Duration) -> Option<Report> {
        (self.state < State::Stopped).then(|| {
            self.state = State::Stopping;
            self.report(limit)
        })
    }

    /// The last report. Any code but 0 lets Windows log an error and start the service again.
    pub fn stopped(&mut self, code: u32) -> Option<Report> {
        (self.state != State::Stopped).then(|| {
            self.state = State::Stopped;
            Report {
                code,
                ..self.report(Duration::ZERO)
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: Duration = Duration::from_secs(5);

    #[test]
    fn a_usual_life() {
        let (mut progress, first) = Progress::begin();
        assert_eq!((first.state, first.checkpoint), (State::Starting, 1));
        assert_eq!(progress.step().unwrap().checkpoint, 2);
        let ready = progress.ready().unwrap();
        // a service that waits for nothing has neither
        assert_eq!(
            (ready.state, ready.checkpoint, ready.hint),
            (State::Running, 0, Duration::ZERO)
        );
        assert_eq!(progress.step(), None);
        assert_eq!(progress.asked_to_stop().unwrap().state, State::Stopping);
        assert_eq!(progress.asked_to_stop(), None);
        let (one, two) = (progress.stopping(LIMIT), progress.stopping(LIMIT));
        assert!(one.unwrap().checkpoint < two.unwrap().checkpoint);
        assert_eq!(two.unwrap().hint, LIMIT);
        assert_eq!(progress.stopped(0).unwrap().state, State::Stopped);
        // one of several threads that end the process was first
        assert_eq!(progress.stopped(1), None);
        assert_eq!(progress.stopping(LIMIT), None);
    }

    #[test]
    fn a_stop_during_the_start_is_never_taken_back() {
        let (mut progress, _) = Progress::begin();
        let asked = progress.asked_to_stop().unwrap();
        let step = progress.step().unwrap();
        assert_eq!(step.state, State::Stopping);
        assert!(step.checkpoint > asked.checkpoint);
        assert_eq!(progress.ready(), None);
        assert_eq!(progress.stopping(LIMIT).unwrap().state, State::Stopping);
    }

    #[test]
    fn a_failed_start_has_a_code() {
        let (mut progress, _) = Progress::begin();
        let failed = progress.stopped(1).unwrap();
        assert_eq!((failed.state, failed.code), (State::Stopped, 1));
    }
}
