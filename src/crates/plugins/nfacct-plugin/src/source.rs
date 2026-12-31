// SPDX-License-Identifier: GPL-3.0-or-later
//! One thing that is asked of the kernel every time, and what to do when it cannot be had.

use netlink::{Errno, Error};

use crate::kernel::Kernel;

pub struct Source<T> {
    read: fn(&mut dyn Kernel) -> Result<T, Error>,
    state: State,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Working,
    Failing,
    /// Given up: the kernel will keep refusing.
    Off,
}

pub enum Reading<T> {
    Value(T),
    /// Nothing this time, and nothing new to say about it.
    Nothing,
    /// The first failure after it worked, or the one that ends the source; worth a line in the log.
    Trouble(Error),
}

impl<T> Source<T> {
    pub fn new(read: fn(&mut dyn Kernel) -> Result<T, Error>) -> Self {
        Source {
            read,
            state: State::Working,
        }
    }

    pub fn is_off(&self) -> bool {
        self.state == State::Off
    }

    pub fn read(&mut self, kernel: &mut dyn Kernel) -> Reading<T> {
        if self.is_off() {
            return Reading::Nothing;
        }
        match (self.read)(kernel) {
            Ok(value) => {
                self.state = State::Working;
                Reading::Value(value)
            }
            Err(error) => {
                let before = self.state;
                self.state = if is_permanent(error) {
                    State::Off
                } else {
                    State::Failing
                };
                if before == State::Working || self.state == State::Off {
                    Reading::Trouble(error)
                } else {
                    Reading::Nothing
                }
            }
        }
    }
}

/// Whether asking again cannot help: no right to ask, or the kernel does not have it.
fn is_permanent(error: Error) -> bool {
    matches!(
        error,
        // the socket of a kernel without netfilter netlink cannot be made
        Error::Socket(Errno::EPROTONOSUPPORT)
            | Error::Refused(
                Errno::EPERM
                    | Errno::EACCES
                    | Errno::EINVAL
                    | Errno::ENOENT
                    | Errno::EOPNOTSUPP
                    | Errno::EPROTONOSUPPORT
            )
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conntrack::{self, CONNECTIONS};
    use crate::kernel::testing::{RECORDED_SEQ, Replay};
    use crate::nfacct::{self, OBJECTS};
    use netlink::testing::{done, error};

    fn said<T>(reading: Reading<T>) -> Option<Error> {
        match reading {
            Reading::Trouble(error) => Some(error),
            _ => None,
        }
    }

    #[test]
    fn a_refused_source_is_given_up() {
        let mut kernel = Replay(vec![(OBJECTS, vec![error(RECORDED_SEQ, -1)])]);
        let mut source = Source::new(nfacct::objects);

        assert!(said(source.read(&mut kernel)).is_some_and(is_permanent));
        assert!(source.is_off());
        assert!(matches!(source.read(&mut kernel), Reading::Nothing));
    }

    #[test]
    fn a_kernel_without_netfilter_netlink_is_given_up() {
        let mut source = Source::<()>::new(|_| Err(Error::Socket(Errno::EPROTONOSUPPORT)));

        assert!(said(source.read(&mut Replay(vec![]))).is_some());
        assert!(source.is_off());
    }

    #[test]
    fn a_passing_failure_is_told_once_and_tried_again() {
        let mut silent = Replay(vec![]);
        let mut source = Source::new(conntrack::connections);

        assert_eq!(said(source.read(&mut silent)), Some(Error::TimedOut));
        assert_eq!(said(source.read(&mut silent)), None);
        assert!(!source.is_off());

        let mut answering = Replay(vec![(CONNECTIONS, vec![done(RECORDED_SEQ, 0)])]);
        assert!(matches!(source.read(&mut answering), Reading::Value(_)));
        assert_eq!(said(source.read(&mut silent)), Some(Error::TimedOut));
    }
}
