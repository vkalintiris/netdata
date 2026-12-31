// SPDX-License-Identifier: GPL-3.0-or-later
//! What ends the making of an answer before it is complete: nobody waits any more, or it became too large.

use std::{
    io::{self, Write},
    time::{Duration, Instant},
};

use nd_plugin::{Answer, Call};

/// The largest answer. The daemon and the Cloud have to hold it too.
const SIZE_MAX: usize = 64 * 1024 * 1024;
/// How many steps or bytes there are between two looks at the clock.
const STEPS: usize = 1024;
const BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    Over,
    TooLarge,
}

impl Stop {
    /// `too_large` is what to tell the caller of an answer that is.
    pub fn answer(self, too_large: &str) -> Answer {
        match self {
            // to a call that was cancelled `nd-plugin` answers by itself
            Self::Over => Answer::error(504, "Request timed out."),
            Self::TooLarge => Answer::error(413, too_large),
        }
    }
}

/// Who waits for the answer, and how long.
pub struct Limits<'a> {
    call: Option<&'a Call>,
    deadline: Option<Instant>,
    size: usize,
}

impl Limits<'static> {
    #[cfg(test)]
    pub fn of_size(size: usize) -> Self {
        Self {
            size,
            ..Self::new(None)
        }
    }

    /// Without a timeout it takes as long as it takes.
    pub fn new(timeout: Option<Duration>) -> Self {
        Self {
            call: None,
            deadline: timeout.and_then(|timeout| Instant::now().checked_add(timeout)),
            size: SIZE_MAX,
        }
    }
}

impl<'a> Limits<'a> {
    pub fn of(call: &'a Call) -> Self {
        Self {
            call: Some(call),
            deadline: None,
            size: SIZE_MAX,
        }
    }

    pub fn check(&self) -> Result<(), Stop> {
        let is_late = self.deadline.is_some_and(|end| Instant::now() >= end);
        match is_late || self.call.is_some_and(Call::is_over) {
            true => Err(Stop::Over),
            false => Ok(()),
        }
    }

    /// For loops: looks only now and then.
    pub fn check_step(&self, step: usize) -> Result<(), Stop> {
        match step % STEPS {
            0 => self.check(),
            _ => Ok(()),
        }
    }

    /// For what is written piece by piece: `size` is how much there is.
    pub fn check_size(&self, size: usize) -> Result<(), Stop> {
        match size > self.size {
            true => Err(Stop::TooLarge),
            false => Ok(()),
        }
    }

    /// The JSON of a value.
    pub fn write(&self, value: &impl serde::Serialize) -> Result<Vec<u8>, Stop> {
        let mut to = Bounded {
            limits: self,
            bytes: Vec::new(),
            next_check: 0,
            stop: None,
        };
        match serde_json::to_writer(&mut to, value) {
            Ok(()) => Ok(to.bytes),
            // only the writer can fail, since all keys are strings
            Err(_) => Err(to.stop.unwrap_or(Stop::TooLarge)),
        }
    }
}

struct Bounded<'a> {
    limits: &'a Limits<'a>,
    bytes: Vec<u8>,
    /// The size at which the clock is looked at again.
    next_check: usize,
    stop: Option<Stop>,
}

impl Write for Bounded<'_> {
    fn write(&mut self, more: &[u8]) -> io::Result<usize> {
        let size = self.bytes.len() + more.len();
        let mut result = self.limits.check_size(size);
        if result.is_ok() && size >= self.next_check {
            self.next_check = size + BYTES;
            result = self.limits.check();
        }
        if let Err(stop) = result {
            self.stop = Some(stop);
            return Err(io::ErrorKind::Other.into());
        }
        self.bytes.extend_from_slice(more);
        Ok(more.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_that_is_too_large_is_refused() {
        let limits = Limits::of_size(10);
        assert_eq!(limits.write(&"12345678").unwrap(), b"\"12345678\"");
        assert_eq!(limits.write(&"123456789"), Err(Stop::TooLarge));
        assert_eq!(Stop::TooLarge.answer("too large").status, 413);
    }

    #[test]
    fn nothing_is_made_after_the_deadline() {
        let limits = Limits::new(Some(Duration::ZERO));
        assert_eq!(limits.check(), Err(Stop::Over));
        assert_eq!(limits.check_step(1), Ok(()));
        assert_eq!(limits.write(&1), Err(Stop::Over));
    }
}
