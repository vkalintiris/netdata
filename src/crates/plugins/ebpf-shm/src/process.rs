// SPDX-License-Identifier: GPL-3.0-or-later
//! The row of a process, version 6, as `src/collectors/ebpf.plugin/ebpfgo.plugin/apps_ebpf_shared_pid_row.h` declares it. The parts for
//! `process`, `shm`, `swap` and `vfs` are left out: the writer does not fill them.

use crate::{bytes::Bytes, segment::Row};

/// What one process did during the interval of the writer. [`Header`](crate::Header) tells which parts have numbers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    pub page_cache: PageCache,
    pub directory_cache: DirectoryCache,
    pub files: Files,
    pub sockets: Sockets,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PageCache {
    /// Changes when the numbers are new, but some versions of the writer do not change it with each interval. [`Self::ends`] does then.
    pub ct: u64,
    pub dirty: i64,
    pub hits: i64,
    pub misses: i64,
    /// The counters at both ends of the interval, only good for telling one interval from another.
    pub ends: [u8; 32],
}

/// The counters at both ends of the interval, not what was counted in it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DirectoryCache {
    pub ct: u64,
    pub now: Lookups,
    pub before: Lookups,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Lookups {
    pub all: u64,
    /// The name was not in the cache.
    pub slow: u64,
    /// There is no such file.
    pub not_found: u64,
}

/// Calls that open and close files.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Files {
    pub ct: u64,
    pub opened: u32,
    pub closed: u32,
    pub open_failed: u32,
    pub close_failed: u32,
    /// Seconds of the interval; zero when the writer does not say.
    pub update_every: u32,
}

/// Bytes, and calls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sockets {
    pub bytes_sent: u64,
    pub bytes_received: u64,
    pub tcp_sent: u64,
    pub tcp_received: u64,
    pub retransmitted: u64,
    pub udp_sent: u64,
    pub udp_received: u64,
    pub closed: u64,
    pub connections_v4: u64,
    pub connections_v6: u64,
    /// Seconds of the interval; zero when the writer does not say.
    pub update_every: u32,
}

/// A segment of one row, written by a C program with the header of the writer: every field has its own number. For the
/// tests of this crate and of its readers.
#[doc(hidden)]
pub const SAMPLE: &[u8] = include_bytes!("../tests/fixtures/processes-v6.bin");

impl Row for Process {
    const SEGMENT: &'static str = "netdata_shm_integration_ebpfgo_v6";
    const SEMAPHORE: &'static str = "netdata_sem_integration_ebpfgo_v6";
    const SIZE: usize = 584;
    const MAX: usize = 32_768;

    fn read(row: &[u8]) -> Self {
        let row = Bytes(row);
        Self {
            pid: row.u32(0),
            page_cache: PageCache::read(row.from(104)),
            directory_cache: DirectoryCache::read(row.from(176)),
            files: Files::read(row.from(256)),
            sockets: Sockets::read(row.from(392)),
        }
    }
}

impl PageCache {
    fn read(from: Bytes<'_>) -> Self {
        Self {
            ct: from.u64(0),
            dirty: from.i64(16),
            hits: from.i64(24),
            misses: from.i64(32),
            ends: from.array(40),
        }
    }
}

impl DirectoryCache {
    fn read(from: Bytes<'_>) -> Self {
        Self {
            ct: from.u64(0),
            now: Lookups::read(from.from(24)),
            before: Lookups::read(from.from(48)),
        }
    }
}

impl Lookups {
    fn read(from: Bytes<'_>) -> Self {
        Self {
            all: from.u64(0),
            slow: from.u64(8),
            not_found: from.u64(16),
        }
    }
}

impl Files {
    fn read(from: Bytes<'_>) -> Self {
        Self {
            ct: from.u64(0),
            opened: from.u32(8),
            closed: from.u32(12),
            open_failed: from.u32(16),
            close_failed: from.u32(20),
            update_every: from.u32(24),
        }
    }
}

impl Sockets {
    fn read(from: Bytes<'_>) -> Self {
        Self {
            bytes_sent: from.u64(0),
            bytes_received: from.u64(8),
            tcp_sent: from.u64(16),
            tcp_received: from.u64(24),
            retransmitted: from.u64(32),
            udp_sent: from.u64(40),
            udp_received: from.u64(48),
            closed: from.u64(56),
            connections_v4: from.u64(64),
            connections_v6: from.u64(72),
            update_every: from.u32(80),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Header;

    #[test]
    fn sizes_and_offsets_are_those_of_c() {
        assert_eq!(SAMPLE.len(), Header::SIZE + Process::SIZE);
        let header = Header::read(Bytes(SAMPLE));
        let expected = Header {
            flags: 31,
            update_every: 7,
            published: 123_456_789_012,
            live: 1,
        };
        assert_eq!(header, expected);

        let row = Process::read(&SAMPLE[Header::SIZE..]);
        assert_eq!(row.pid, 1001);
        let page_cache = PageCache {
            ct: 11,
            dirty: 13,
            hits: 14,
            misses: 15,
            ends: row.page_cache.ends,
        };
        assert_eq!(row.page_cache, page_cache);
        let ends: Vec<u8> = (16u32..24).flat_map(u32::to_ne_bytes).collect();
        assert_eq!(row.page_cache.ends[..], ends);
        let lookups = |all| Lookups {
            all,
            slow: all + 1,
            not_found: all + 2,
        };
        let directory_cache = DirectoryCache {
            ct: 31,
            now: lookups(32),
            before: lookups(35),
        };
        assert_eq!(row.directory_cache, directory_cache);
        let files = Files {
            ct: 41,
            opened: 42,
            closed: 43,
            open_failed: 44,
            close_failed: 45,
            update_every: 46,
        };
        assert_eq!(row.files, files);
        let sockets = Sockets {
            bytes_sent: 51,
            bytes_received: 52,
            tcp_sent: 53,
            tcp_received: 54,
            retransmitted: 55,
            udp_sent: 56,
            udp_received: 57,
            closed: 58,
            connections_v4: 59,
            connections_v6: 60,
            update_every: 61,
        };
        assert_eq!(row.sockets, sockets);
    }
}
