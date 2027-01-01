// SPDX-License-Identifier: GPL-3.0-or-later
//! The names of signals.

use std::fmt;

use nix::sys::signal::Signal;

/// A signal number and its `si_code`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct SignalCode {
    pub signo: i32,
    pub code: i32,
}

impl SignalCode {
    /// What there is to say beyond the names: nothing.
    pub(crate) fn describe(&self, _out: &mut impl fmt::Write) -> fmt::Result {
        Ok(())
    }
}

impl fmt::Display for SignalCode {
    /// Such as `SIGSEGV/SEGV_MAPERR`, with numbers for what has no name. Does not allocate.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match Signal::try_from(self.signo) {
            // C's name of SIGIO
            Ok(Signal::SIGIO) => f.write_str("SIGPOLL")?,
            Ok(signal) => f.write_str(signal.as_str())?,
            Err(_) => write!(f, "{}", self.signo)?,
        }
        f.write_str("/")?;

        match nd_sys::unix::signal_code_name(self.signo, self.code) {
            Some(name) => f.write_str(name),
            None => write!(f, "{}", self.code),
        }
    }
}
