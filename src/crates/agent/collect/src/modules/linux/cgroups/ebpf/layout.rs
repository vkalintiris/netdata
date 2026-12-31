// SPDX-License-Identifier: GPL-3.0-or-later
//! The bytes of the segment of the eBPF plugin, version 6, as `apps_ebpf_shared_pid_row.h` declares them. It is a header
//! and rows sorted by process id. Only what cgroups use is taken out of a row.

pub(super) const HEADER: usize = 24;
pub(super) const ROW: usize = 584;
/// The most rows that the plugin makes a segment for.
pub(super) const ROWS_MAX: usize = 32_768;

/// Which of the fields of the rows are filled.
pub(super) const CACHESTAT: u32 = 1;
pub(super) const SOCKET: u32 = 2;
pub(super) const DCSTAT: u32 = 4;
pub(super) const FD: u32 = 8;
pub(super) const FD_ERRORS: u32 = 16;

/// Where the parts of a row start.
const AT_CACHESTAT: usize = 104;
const AT_DC: usize = 176;
const AT_FD: usize = 256;
const AT_SOCKET: usize = 392;

fn bytes<const N: usize>(from: &[u8], at: usize) -> [u8; N] {
    let mut bytes = [0; N];
    if let Some(found) = from.get(at..at + N) {
        bytes.copy_from_slice(found);
    }
    bytes
}

fn u32_at(from: &[u8], at: usize) -> u32 {
    u32::from_ne_bytes(bytes(from, at))
}

fn u64_at(from: &[u8], at: usize) -> u64 {
    u64::from_ne_bytes(bytes(from, at))
}

fn i64_at(from: &[u8], at: usize) -> i64 {
    i64::from_ne_bytes(bytes(from, at))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Header {
    pub flags: u32,
    /// Seconds between two publications; zero when the writer does not say.
    pub update_every: u32,
    /// Microseconds of the monotonic clock; zero when no writer lives.
    pub published: u64,
    /// Rows that are filled.
    pub live: u32,
}

impl Header {
    pub fn read(from: &[u8; HEADER]) -> Self {
        Self {
            flags: u32_at(from, 0),
            update_every: u32_at(from, 4),
            published: u64_at(from, 8),
            live: u32_at(from, 16),
        }
    }
}

/// The page cache, over the interval of the plugin.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Cachestat {
    /// Changes when the plugin publishes new numbers, but not for every plugin.
    pub ct: u64,
    pub dirty: i64,
    pub hit: i64,
    pub miss: i64,
    /// The counters at both ends of the interval.
    pub ends: [u8; 32],
}

/// The directory cache: counters at both ends of the interval, as references, slow lookups and files not found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Dcstat {
    pub ct: u64,
    pub current: [u64; 3],
    pub previous: [u64; 3],
}

/// Calls on files during the interval.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Fd {
    pub ct: u64,
    pub open: u32,
    pub close: u32,
    pub open_errors: u32,
    pub close_errors: u32,
    pub update_every: u32,
}

/// Traffic during the interval.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Socket {
    pub bytes_sent: u64,
    pub bytes_received: u64,
    pub tcp_sent: u64,
    pub tcp_received: u64,
    pub retransmit: u64,
    pub udp_sent: u64,
    pub udp_received: u64,
    pub connections_v4: u64,
    pub connections_v6: u64,
    pub update_every: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Row {
    pub pid: u32,
    pub cachestat: Cachestat,
    pub dc: Dcstat,
    pub fd: Fd,
    pub socket: Socket,
}

impl Row {
    /// Of one row of [`ROW`] bytes.
    pub fn read(row: &[u8]) -> Self {
        let cache = |at| AT_CACHESTAT + at;
        let dc = |at| u64_at(row, AT_DC + at);
        let fd = |at| u32_at(row, AT_FD + at);
        let socket = |at| u64_at(row, AT_SOCKET + at);
        Self {
            pid: u32_at(row, 0),
            cachestat: Cachestat {
                ct: u64_at(row, cache(0)),
                dirty: i64_at(row, cache(16)),
                hit: i64_at(row, cache(24)),
                miss: i64_at(row, cache(32)),
                ends: bytes(row, cache(40)),
            },
            dc: Dcstat {
                ct: dc(0),
                current: [dc(24), dc(32), dc(40)],
                previous: [dc(48), dc(56), dc(64)],
            },
            fd: Fd {
                ct: u64_at(row, AT_FD),
                open: fd(8),
                close: fd(12),
                open_errors: fd(16),
                close_errors: fd(20),
                update_every: fd(24),
            },
            socket: Socket {
                bytes_sent: socket(0),
                bytes_received: socket(8),
                tcp_sent: socket(16),
                tcp_received: socket(24),
                retransmit: socket(32),
                udp_sent: socket(40),
                udp_received: socket(48),
                connections_v4: socket(64),
                connections_v6: socket(72),
                update_every: u32_at(row, AT_SOCKET + 80),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A segment of one row, written by a C program with the header of the plugin: every field has its own number.
    const SEGMENT: &[u8] = include_bytes!("testdata/segment-v6.bin");

    #[test]
    fn sizes_and_offsets_are_those_of_c() {
        assert_eq!(SEGMENT.len(), HEADER + ROW);
        let header = Header::read(&bytes(SEGMENT, 0));
        let expected = Header {
            flags: 31,
            update_every: 7,
            published: 123_456_789_012,
            live: 1,
        };
        assert_eq!(header, expected);
        let row = Row::read(&SEGMENT[HEADER..]);
        let ends: Vec<u8> = (16u32..24).flat_map(u32::to_ne_bytes).collect();
        let expected = Row {
            pid: 1001,
            cachestat: Cachestat {
                ct: 11,
                dirty: 13,
                hit: 14,
                miss: 15,
                ends: bytes(&ends, 0),
            },
            dc: Dcstat {
                ct: 31,
                current: [32, 33, 34],
                previous: [35, 36, 37],
            },
            fd: Fd {
                ct: 41,
                open: 42,
                close: 43,
                open_errors: 44,
                close_errors: 45,
                update_every: 46,
            },
            socket: Socket {
                bytes_sent: 51,
                bytes_received: 52,
                tcp_sent: 53,
                tcp_received: 54,
                retransmit: 55,
                udp_sent: 56,
                udp_received: 57,
                connections_v4: 59,
                connections_v6: 60,
                update_every: 61,
            },
        };
        assert_eq!(row, expected);
    }
}
