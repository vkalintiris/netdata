// SPDX-License-Identifier: GPL-3.0-or-later
//! What this program asks netfilter over netlink, which only callers with `CAP_NET_ADMIN` may.

use std::time::Duration;

use netlink::{Client, Error, Record, SockProtocol};

/// A dump that the kernel leaves silent for this long is given up, so that collection goes on.
const PATIENCE: Duration = Duration::from_secs(1);
/// `struct nfgenmsg`: address family, version, resource id. All zero asks for every family.
const NFGEN_HEADER: usize = 4;

/// What to ask for: one `NFNL_SUBSYS_*` subsystem and one of its message types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Query {
    pub subsystem: u8,
    pub message: u8,
}

/// Where dumps come from; tests replace the kernel.
pub trait Kernel {
    /// Calls `record` for each record of the answer, as [`Client::dump`] does.
    fn records(&mut self, query: Query, record: &mut Record) -> Result<(), Error>;
}

impl Kernel for Client {
    fn records(&mut self, query: Query, record: &mut Record) -> Result<(), Error> {
        let message_type = u16::from(query.subsystem) << 8 | u16::from(query.message);
        self.dump(message_type, &[0; NFGEN_HEADER], record)
    }
}

pub fn client() -> Client {
    Client::new(SockProtocol::NetlinkNetFilter, PATIENCE)
}

/// The attributes of a record.
pub fn attributes(record: &[u8]) -> Result<&[u8], Error> {
    record.get(NFGEN_HEADER..).ok_or(Error::Malformed)
}

#[cfg(test)]
pub mod testing {
    use netlink::{Dump, Error, Progress, Record};

    use super::{Kernel, Query};

    /// The sequence number of the requests whose answers are in `tests/fixtures`.
    pub const RECORDED_SEQ: u32 = 7;

    /// Answers each query with the datagrams recorded or built for it.
    pub struct Replay(pub Vec<(Query, Vec<Vec<u8>>)>);

    impl Kernel for Replay {
        fn records(&mut self, query: Query, record: &mut Record) -> Result<(), Error> {
            let (_, datagrams) = self
                .0
                .iter()
                .find(|(recorded, _)| *recorded == query)
                .ok_or(Error::TimedOut)?;
            let mut dump = Dump::new(RECORDED_SEQ);
            for datagram in datagrams {
                if dump.feed(datagram, record)? == Progress::Done {
                    return Ok(());
                }
            }
            Err(Error::TimedOut)
        }
    }
}
