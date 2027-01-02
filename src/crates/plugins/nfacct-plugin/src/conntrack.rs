// SPDX-License-Identifier: GPL-3.0-or-later
//! The connection tracker's statistics, which the kernel keeps per processor, added up.

use netlink::{Error, attributes};

use crate::kernel::{self, Kernel, Query};

/// `IPCTNL_MSG_CT_GET_STATS_CPU` of `NFNL_SUBSYS_CTNETLINK`.
pub const CONNECTIONS: Query = Query {
    subsystem: 1,
    message: 4,
};
/// `IPCTNL_MSG_EXP_GET_STATS_CPU` of `NFNL_SUBSYS_CTNETLINK_EXP`.
pub const EXPECTATIONS: Query = Query {
    subsystem: 2,
    message: 3,
};

/// The values of `enum ctattr_stats_cpu` that are charted. Newer kernels no longer send
/// searched, new, ignore, delete and delete_list; those stay zero.
#[derive(Clone, Copy, Debug)]
pub enum Connection {
    Searched = 1,
    Found = 2,
    New = 3,
    Invalid = 4,
    Ignore = 5,
    Delete = 6,
    DeleteList = 7,
    Insert = 8,
    InsertFailed = 9,
    Drop = 10,
    EarlyDrop = 11,
    IcmpError = 12,
    SearchRestart = 13,
}

/// `enum ctattr_stats_exp`.
#[derive(Clone, Copy, Debug)]
pub enum Expectation {
    New = 1,
    Create = 2,
    Delete = 3,
}

/// Sums over all processors, indexed by attribute type.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Sums([u64; 14]);

impl Sums {
    pub fn connection(&self, counter: Connection) -> u64 {
        self.at(counter as usize)
    }

    pub fn expectation(&self, counter: Expectation) -> u64 {
        self.at(counter as usize)
    }

    fn at(&self, index: usize) -> u64 {
        self.0.get(index).copied().unwrap_or(0)
    }

    /// Adds the counters of one processor; attributes that are not charted are passed over.
    fn add(&mut self, record: &[u8]) -> Result<(), Error> {
        for attribute in attributes(record) {
            let attribute = attribute?;
            if let Some(sum) = self.0.get_mut(usize::from(attribute.kind)) {
                *sum = sum.wrapping_add(u64::from(attribute.be32()?));
            }
        }
        Ok(())
    }
}

pub fn connections(kernel: &mut dyn Kernel) -> Result<Sums, Error> {
    sum(kernel, CONNECTIONS)
}

pub fn expectations(kernel: &mut dyn Kernel) -> Result<Sums, Error> {
    sum(kernel, EXPECTATIONS)
}

fn sum(kernel: &mut dyn Kernel, query: Query) -> Result<Sums, Error> {
    let mut sums = Sums::default();
    kernel.records(query, &mut |_, record| {
        sums.add(kernel::attributes(record)?)
    })?;
    Ok(sums)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::testing::Replay;
    use netlink::testing::attribute;

    /// Answers of Linux 6.12 in a network namespace of its own, after three packets that
    /// connection tracking holds to be invalid.
    fn recorded() -> Replay {
        let answer = |records: &[u8], done: &[u8]| vec![records.to_vec(), done.to_vec()];
        Replay(vec![
            (
                CONNECTIONS,
                answer(
                    include_bytes!("../tests/fixtures/conntrack-stats-records.nl"),
                    include_bytes!("../tests/fixtures/conntrack-stats-done.nl"),
                ),
            ),
            (
                EXPECTATIONS,
                answer(
                    include_bytes!("../tests/fixtures/expectation-stats-records.nl"),
                    include_bytes!("../tests/fixtures/expectation-stats-done.nl"),
                ),
            ),
        ])
    }

    #[test]
    fn recorded_answers_of_the_kernel() {
        let mut kernel = recorded();
        let sums = connections(&mut kernel).unwrap();
        assert_eq!(sums.connection(Connection::Invalid), 12);
        assert_eq!(sums.connection(Connection::Found), 0);
        assert_eq!(expectations(&mut kernel), Ok(Sums::default()));
    }

    #[test]
    fn processors_are_added_up() {
        let cpu = |found: u32, drop: u32| {
            [
                attribute(2, &found.to_be_bytes()),
                attribute(10, &drop.to_be_bytes()),
                // chain_toolong, which no chart has
                attribute(15, &7u32.to_be_bytes()),
            ]
            .concat()
        };
        let mut sums = Sums::default();
        sums.add(&cpu(u32::MAX, 1)).unwrap();
        sums.add(&cpu(2, 3)).unwrap();

        assert_eq!(sums.connection(Connection::Found), u64::from(u32::MAX) + 2);
        assert_eq!(sums.connection(Connection::Drop), 4);
        assert_eq!(sums.connection(Connection::Insert), 0);
    }

    #[test]
    fn a_counter_of_a_wrong_size_is_malformed() {
        let result = Sums::default().add(&attribute(2, &[0; 8]));
        assert_eq!(result, Err(Error::Malformed));
    }
}
