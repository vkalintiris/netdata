// SPDX-License-Identifier: GPL-3.0-or-later
//! What each process does with its sockets, from the segment `netdata_shm_integration_ebpfgo_v6`.
//! `src/collectors/ebpf.plugin/ebpfgo.plugin/apps_ebpf_shared_pid_row.h` describes it.

use super::{Bytes, Rates, SocketRates, segment::Segment};

const ROW: usize = 584;
const ROWS_MAX: usize = 32_768;
/// The rows have numbers about sockets.
const HAS_SOCKETS: u32 = 2;
/// Where these numbers are in a row.
const AT: usize = 392;

pub fn rates() -> SocketRates {
    let segment = Segment::new(
        "netdata_shm_integration_ebpfgo_v6",
        "netdata_sem_integration_ebpfgo_v6",
        ROW,
        ROWS_MAX,
    );
    match segment.read() {
        Some(found) if found.flags & HAS_SOCKETS != 0 => parse(&found.rows),
        _ => SocketRates::default(),
    }
}

fn parse(rows: &[u8]) -> SocketRates {
    let read = |row: &[u8; ROW]| {
        let row = Bytes(row);
        let every = u64::from(row.u32(AT + 80).max(1));
        let mut rates = Rates::default();
        for (index, rate) in rates.iter_mut().enumerate() {
            *rate = row.u64(AT + index * 8).saturating_add(every / 2) / every;
        }
        (row.u32(0), rates)
    };
    SocketRates(rows.as_chunks().0.iter().map(read).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_of_an_interval_become_rates() {
        let mut row = vec![0; ROW * 2];
        row[..4].copy_from_slice(&7u32.to_ne_bytes());
        for (index, value) in (1u64..=10).enumerate() {
            let at = AT + index * 8;
            row[at..at + 8].copy_from_slice(&(value * 10 + 5).to_ne_bytes());
        }
        row[AT + 80..AT + 84].copy_from_slice(&10u32.to_ne_bytes());
        let rates = parse(&row);
        // rounded, not cut
        assert_eq!(rates.of(7), [2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
        assert_eq!(rates.of(8), Rates::default());
    }
}
