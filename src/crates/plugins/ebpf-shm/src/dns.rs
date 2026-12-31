// SPDX-License-Identifier: GPL-3.0-or-later
//! The row of a DNS query, version 2, as `src/collectors/ebpf.plugin/ebpfgo.plugin/apps_ebpf_shared_dns_row.h` declares it.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::{bytes::Bytes, segment::Row};

const UDP: u8 = 17;

/// One of the last queries of this host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DnsQuery {
    /// Empty when the writer could not read it.
    pub domain: String,
    /// 1 for an address of IPv4, 28 of IPv6, and so on.
    pub query_type: u16,
    pub over_udp: bool,
    pub server: IpAddr,
    pub latency_us: u64,
    pub timed_out: bool,
    pub response_code: u16,
}

impl Row for DnsQuery {
    const SEGMENT: &'static str = "netdata_shm_ebpfgo_dns_v2";
    const SEMAPHORE: &'static str = "netdata_sem_ebpfgo_dns_v2";
    const SIZE: usize = 320;
    const MAX: usize = 1000;

    fn read(row: &[u8]) -> Self {
        let row = Bytes(row);
        let domain: [u8; 256] = row.array(48);
        let domain = domain.split(|byte| *byte == 0).next().unwrap_or_default();
        Self {
            domain: String::from_utf8_lossy(domain).into_owned(),
            query_type: row.u16(306),
            over_udp: row.u8(310) == UDP,
            server: match row.u8(311) {
                4 => Ipv4Addr::from(row.array(16)).into(),
                _ => Ipv6Addr::from(row.array(16)).into(),
            },
            latency_us: row.u64(8),
            timed_out: row.u8(312) != 0,
            response_code: row.u16(308),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_are_queries() {
        let mut row = [0; DnsQuery::SIZE];
        row[8..16].copy_from_slice(&1500u64.to_ne_bytes());
        row[16..20].copy_from_slice(&[192, 0, 2, 53]);
        row[48..59].copy_from_slice(b"example.com");
        row[306..308].copy_from_slice(&28u16.to_ne_bytes());
        row[308..310].copy_from_slice(&3u16.to_ne_bytes());
        row[310..313].copy_from_slice(&[17, 4, 1]);
        let expected = DnsQuery {
            domain: "example.com".into(),
            query_type: 28,
            over_udp: true,
            server: [192, 0, 2, 53].into(),
            latency_us: 1500,
            timed_out: true,
            response_code: 3,
        };
        assert_eq!(DnsQuery::read(&row), expected);

        let mut row = [0; DnsQuery::SIZE];
        row[16..18].copy_from_slice(&[0x20, 1]);
        row[310..312].copy_from_slice(&[6, 6]);
        let query = DnsQuery::read(&row);
        assert_eq!(query.server.to_string(), "2001::");
        assert!(query.domain.is_empty() && !query.over_udp && !query.timed_out);
    }
}
