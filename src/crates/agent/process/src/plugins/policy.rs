// SPDX-License-Identifier: GPL-3.0-or-later
//! When a plugin that stopped is started again (`pluginsd_worker_thread()`).

use std::time::Duration;

use crate::child::{Ended, Exit, Sent};

/// How many runs in a row may collect nothing.
const SERIAL_FAILURES_MAX: u32 = 10;

/// Why the handler left a connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// The lines ended, or the handler had no other complaint.
    Closed,
    /// The plugin asked not to be started again (`DISABLE`).
    Disabled,
    /// The daemon could not take the data now; not the fault of the plugin.
    Retry,
    /// The output could not be parsed.
    ProtocolError,
}

/// The verdict on one connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report {
    /// How many times values were collected.
    pub collections: u64,
    pub end: End,
}

/// Why a plugin will not be started again until the daemon restarts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GiveUp {
    Disabled,
    /// It failed and never collected anything.
    NeverCollected,
    /// Too many runs in a row collected nothing.
    TooManyFailures,
    /// It crashed, had to be killed, or how it ended is unknown.
    ExitedAbnormally,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Next {
    Restart(Duration),
    GiveUp(GiveUp),
}

#[derive(Debug, Default)]
pub(super) struct History {
    pub(crate) collections: u64,
    pub(crate) serial_failures: u32,
}

/// What C makes of an exit: the code, or zero for a plugin that was stopped on purpose, or nothing.
fn code(ended: &Ended) -> Option<i32> {
    // what a shell makes of SIGKILL
    const KILLED: i32 = 128 + 9;
    match ended.exit() {
        Exit::Code(code) => Some(code),
        Exit::Stopped => Some(0),
        // from outside, likely the OOM killer: a failed run like any other
        Exit::Killed if ended.sent == Sent::Nothing => Some(KILLED),
        Exit::Killed | Exit::Crashed | Exit::Unknown => None,
    }
}

impl History {
    pub fn judge(&mut self, report: Report, ended: &Ended, update_every: u32) -> Next {
        if report.collections != 0 {
            self.collections = self.collections.saturating_add(report.collections);
            self.serial_failures = 0;
        } else if report.end != End::Retry {
            self.serial_failures = self.serial_failures.saturating_add(1);
        }
        if report.end == End::Disabled {
            return Next::GiveUp(GiveUp::Disabled);
        }
        let interval = Duration::from_secs(u64::from(update_every.max(1)));
        let backoff = interval * 10;
        let Some(code) = code(ended) else {
            return Next::GiveUp(GiveUp::ExitedAbnormally);
        };
        match report.end {
            End::Retry => Next::Restart(interval),
            // after a disconnect the exit code says nothing about the failure
            End::ProtocolError => self.failure(backoff),
            _ if code != 0 => self.failure(backoff),
            _ if self.collections != 0 => Next::Restart(interval),
            _ if self.serial_failures <= SERIAL_FAILURES_MAX => Next::Restart(backoff),
            _ => Next::GiveUp(GiveUp::TooManyFailures),
        }
    }

    fn failure(&self, backoff: Duration) -> Next {
        if self.collections == 0 {
            Next::GiveUp(GiveUp::NeverCollected)
        } else if self.serial_failures <= SERIAL_FAILURES_MAX {
            Next::Restart(backoff)
        } else {
            Next::GiveUp(GiveUp::TooManyFailures)
        }
    }
}

#[cfg(all(test, unix))]
mod tests;
