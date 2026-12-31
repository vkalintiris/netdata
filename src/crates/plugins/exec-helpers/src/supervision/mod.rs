// SPDX-License-Identifier: GPL-3.0-or-later
//! The process that stays behind a command until none of its descendants is left.
//!
//! The kernel gives orphans among the descendants to the supervisor (a "subreaper"), so all of them end as its
//! children, whatever process group they made for themselves. "No child is left", which only `waitpid()` can say, is
//! the one proof that the command is gone: neither time nor a listing of processes is.
//!
//! The caller speaks with the supervisor over two pipes ([`ProtocolPipes`]). Anything on the control pipe, its end, the
//! loss of the reader of the status pipe, or a signal that asks for the end stops the command.
//!
//! How the descendants are killed is left to the two programs, which differ in what they can rely on.

use std::os::fd::{AsFd, BorrowedFd};
use std::process::ExitStatus;

use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags, poll};
use nix::sys::prctl;
use nix::sys::signal::{SigSet, SigmaskHow, Signal, sigprocmask};
use nix::sys::signalfd::{SfdFlags, SignalFd};
use nix::unistd::Pid;

use crate::signals;
use crate::sys::{Disposition, reap_one, set_disposition};

mod pipes;

pub use pipes::ProtocolPipes;

/// The signals that the supervisor takes as messages: the end of a child, and four requests to stop.
const WATCHED: [Signal; 5] = [
    Signal::SIGCHLD,
    Signal::SIGTERM,
    Signal::SIGINT,
    Signal::SIGHUP,
    Signal::SIGQUIT,
];

/// Work is cut into pieces of this size, so that a flood of children cannot hide a request to stop.
const BATCH: usize = 256;

pub struct Supervisor {
    events: SignalFd,
    caller: CallerSignals,
}

/// How the caller had set the signals that the supervisor changes.
struct CallerSignals {
    mask: SigSet,
    dispositions: [Disposition; WATCHED.len()],
}

impl Supervisor {
    /// Makes this process a supervisor. To be called before the command is forked: a child that ends at once would be
    /// missed otherwise.
    pub fn begin() -> nix::Result<Self> {
        let mut watched = SigSet::empty();
        for signal in WATCHED {
            watched.add(signal);
        }
        let mut mask = SigSet::empty();
        sigprocmask(SigmaskHow::SIG_BLOCK, Some(&watched), Some(&mut mask))?;

        // An ignored signal is never delivered, and an ignored SIGCHLD lets the kernel reap in our place.
        let mut dispositions = [Disposition::Default; WATCHED.len()];
        for (signal, previous) in WATCHED.into_iter().zip(&mut dispositions) {
            *previous = set_disposition(signal, Disposition::Default)?;
        }
        // A caller that is gone must not end the supervisor before the command is gone too.
        set_disposition(Signal::SIGPIPE, Disposition::Ignore)?;

        let events =
            SignalFd::with_flags(&watched, SfdFlags::SFD_CLOEXEC | SfdFlags::SFD_NONBLOCK)?;
        prctl::set_child_subreaper(true)?;
        Ok(Self {
            events,
            caller: CallerSignals { mask, dispositions },
        })
    }

    /// In the child: puts the signals back as the caller had them, except SIGPIPE, which gets its usual effect.
    pub fn restore_signals_of_caller(&self) -> nix::Result<()> {
        for (signal, disposition) in WATCHED.into_iter().zip(self.caller.dispositions) {
            set_disposition(signal, disposition)?;
        }
        sigprocmask(SigmaskHow::SIG_SETMASK, Some(&self.caller.mask), None)?;
        signals::restore_sigpipe();
        Ok(())
    }

    /// Sleeps until a child ends, `also` can be read, or the caller wants the command to stop, and says whether it
    /// does. `caller` is `None` once it was told to stop: its pipes would wake us again and again.
    pub fn wait(
        &self,
        caller: Option<&ProtocolPipes>,
        also: Option<BorrowedFd<'_>>,
        milliseconds: u16,
    ) -> bool {
        let mut watched = vec![PollFd::new(self.events.as_fd(), PollFlags::POLLIN)];
        if let Some(pipes) = caller {
            watched.extend(pipes.poll_for_stop());
        }
        let of_caller = 1..watched.len();
        watched.extend(also.map(|fd| PollFd::new(fd, PollFlags::POLLIN)));

        match poll(&mut watched, milliseconds) {
            Ok(_) => {}
            Err(Errno::EINTR) => return false,
            Err(_) => return true,
        }
        let caller_stops = watched
            .get(of_caller)
            .is_some_and(|pipes| pipes.iter().any(|pipe| pipe.any() != Some(false)));
        self.signal_asks_to_stop() || caller_stops
    }

    /// Reads the signals that came, up to a limit; the rest wakes the next `wait()`.
    fn signal_asks_to_stop(&self) -> bool {
        let mut stop = false;
        for _ in 0..BATCH {
            match self.events.read_signal() {
                Ok(Some(signal)) => stop |= signal.ssi_signo != Signal::SIGCHLD as u32,
                Ok(None) | Err(_) => break,
            }
        }
        stop
    }
}

/// What one round of reaping found.
pub struct Reaped {
    /// How the command itself ended, if that was in this round.
    pub command: Option<ExitStatus>,
    pub remaining: Remaining,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Remaining {
    /// The kernel says that there is no child: all descendants are gone.
    Nothing,
    /// The children that are left still run.
    Running,
    /// The round reached its limit.
    Unknown,
    Failed(Errno),
}

/// Reaps the children that have ended. `command` is the first one, whose end is reported.
pub fn reap_ended(command: Pid) -> Reaped {
    let mut result = Reaped {
        command: None,
        remaining: Remaining::Unknown,
    };
    for _ in 0..BATCH {
        match reap_one() {
            Ok(Some((pid, status))) if pid == command => result.command = Some(status),
            Ok(Some(_)) | Err(Errno::EINTR) => {}
            Ok(None) => {
                result.remaining = Remaining::Running;
                break;
            }
            Err(Errno::ECHILD) => {
                result.remaining = Remaining::Nothing;
                break;
            }
            Err(error) => {
                result.remaining = Remaining::Failed(error);
                break;
            }
        }
    }
    result
}
