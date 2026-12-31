// SPDX-License-Identifier: GPL-3.0-or-later
//! The little of netlink that the plugins need: ask the kernel for a dump, get its records.
//!
//! A program calls [`Client::dump`] with a message type and the body of its request. The client
//! sends it and receives datagrams into one buffer; [`Dump`] puts the answer together and calls
//! the program once for each record. The program reads the record: the fixed structure of its
//! protocol with [`u32_at`] and the like, what follows it with [`attributes`]. Nothing is
//! allocated for a record.
//!
//! What the kernel sends is not trusted to have the lengths that it says it has.
#![cfg(target_os = "linux")]

mod client;
mod dump;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
mod wire;

pub use client::Client;
pub use dump::{Dump, Progress};
pub use nix::errno::Errno;
pub use nix::sys::socket::SockProtocol;
pub use wire::{Attribute, attributes, bytes_at, u32_at};

/// What a program does with one record: its message type, and what follows the netlink header.
/// An error gives the dump up.
pub type Record<'a> = dyn FnMut(u16, &[u8]) -> Result<(), Error> + 'a;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The kernel answered the request with an error.
    Refused(Errno),
    /// A system call on the socket failed.
    Socket(Errno),
    TimedOut,
    Truncated,
    /// The kernel's list changed while it was being dumped. All records of the answer were seen,
    /// but some may be missing or double.
    Interrupted,
    Malformed,
}

/// Asks again while the dump was interrupted, `attempts` times in all, and gives the last result.
/// Each call of `ask` starts over: it drops what the call before it collected.
pub fn retry_interrupted(
    attempts: usize,
    mut ask: impl FnMut() -> Result<(), Error>,
) -> Result<(), Error> {
    for _ in 1..attempts {
        match ask() {
            Err(Error::Interrupted) => {}
            result => return result,
        }
    }
    ask()
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Refused(errno) => write!(f, "the kernel refused the request: {errno}"),
            Error::Socket(errno) => write!(f, "netlink socket: {errno}"),
            Error::TimedOut => f.write_str("the kernel did not answer in time"),
            Error::Truncated => f.write_str("the answer did not fit the buffer"),
            Error::Interrupted => f.write_str("the dump was interrupted by a change"),
            Error::Malformed => f.write_str("the answer is malformed"),
        }
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_interrupted_dump_is_asked_again() {
        for (interruptions, last) in [(0, Ok(())), (2, Ok(())), (9, Err(Error::Interrupted))] {
            let mut asked = 0;
            let result = retry_interrupted(3, || {
                asked += 1;
                if asked <= interruptions {
                    Err(Error::Interrupted)
                } else {
                    Ok(())
                }
            });
            assert_eq!((result, asked), (last, (interruptions + 1).min(3)));
        }
        let mut asked = 0;
        let result = retry_interrupted(3, || {
            asked += 1;
            Err(Error::TimedOut)
        });
        assert_eq!((result, asked), (Err(Error::TimedOut), 1));
    }
}
