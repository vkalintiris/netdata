// SPDX-License-Identifier: GPL-3.0-or-later
//! What asks the daemon for something from outside: signals, and `logind` when the machine goes down.

use nd_log::fatal;
use nd_status_file::ExitReason;
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::mpsc::UnboundedSender;

use super::{logind, sys};
use crate::daemon::Request;

fn listen(kind: SignalKind) -> Signal {
    match signal(kind) {
        Ok(signal) => signal,
        Err(e) => fatal!("Cannot wait for signals: {e}"),
    }
}

pub struct Requests {
    interrupt: Signal,
    quit: Signal,
    terminate: Signal,
    hangup: Signal,
    user2: Signal,
}

impl Requests {
    /// Listens from now on, and also gives what arrived since the start of the process. `exit` is for `logind`.
    pub fn listen(exit: &UnboundedSender<ExitReason>) -> Self {
        let requests = Self {
            interrupt: listen(SignalKind::interrupt()),
            quit: listen(SignalKind::quit()),
            terminate: listen(SignalKind::terminate()),
            hangup: listen(SignalKind::hangup()),
            user2: listen(SignalKind::user_defined2()),
        };
        sys::raise_held();
        if nd_sys::HAS_SYSTEMD {
            tokio::spawn(logind::run(exit.clone()));
        }
        requests
    }

    pub async fn next(&mut self) -> Request {
        tokio::select! {
            _ = self.interrupt.recv() => Request::Exit(ExitReason::SIGINT, "SIGINT"),
            _ = self.quit.recv() => Request::Exit(ExitReason::SIGQUIT, "SIGQUIT"),
            _ = self.terminate.recv() => Request::Exit(ExitReason::SIGTERM, "SIGTERM"),
            _ = self.hangup.recv() => Request::ReopenLogs,
            _ = self.user2.recv() => Request::ReloadHealth,
        }
    }
}
