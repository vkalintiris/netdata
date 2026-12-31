// SPDX-License-Identifier: GPL-3.0-or-later
//! The last DNS queries of this host, from the segment `netdata_shm_ebpfgo_dns_v2`.
//! `src/collectors/ebpf.plugin/ebpfgo.plugin/apps_ebpf_shared_dns_row.h` describes it.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use super::{Bytes, segment::Segment};

const ROW: usize = 320;
const ROWS_MAX: usize = 1000;
const UDP: u8 = 17;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DnsQuery {
    /// Empty when the plugin could not read it.
    pub domain: String,
    pub query_type: u16,
    pub over_udp: bool,
    pub server: IpAddr,
    pub latency_us: u64,
    pub timed_out: bool,
    pub response_code: u16,
}

/// None when the eBPF plugin does not run or does not look at DNS.
pub fn queries() -> Option<Vec<DnsQuery>> {
    let segment = Segment::new(
        "netdata_shm_ebpfgo_dns_v2",
        "netdata_sem_ebpfgo_dns_v2",
        ROW,
        ROWS_MAX,
    );
    Some(parse(&segment.read()?.rows))
}

fn parse(rows: &[u8]) -> Vec<DnsQuery> {
    rows.as_chunks::<ROW>()
        .0
        .iter()
        .map(|row| {
            let row = Bytes(row);
            let domain: [u8; 256] = row.array(48);
            let end = domain.iter().position(|byte| *byte == 0);
            let domain = domain.split_at(end.unwrap_or(domain.len())).0;
            DnsQuery {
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
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_are_queries() {
        let mut v4 = [0; ROW];
        v4[8..16].copy_from_slice(&1500u64.to_ne_bytes());
        v4[16..20].copy_from_slice(&[192, 0, 2, 53]);
        v4[48..59].copy_from_slice(b"example.com");
        v4[306..308].copy_from_slice(&28u16.to_ne_bytes());
        v4[308..310].copy_from_slice(&3u16.to_ne_bytes());
        v4[310..313].copy_from_slice(&[17, 4, 1]);
        let mut v6 = [0; ROW];
        v6[16] = 0x20;
        v6[17] = 1;
        v6[310..313].copy_from_slice(&[6, 6, 0]);
        let found = parse(&[v4, v6].concat());
        assert_eq!(
            found[0],
            DnsQuery {
                domain: "example.com".into(),
                query_type: 28,
                over_udp: true,
                server: [192, 0, 2, 53].into(),
                latency_us: 1500,
                timed_out: true,
                response_code: 3,
            }
        );
        assert_eq!(found[1].server.to_string(), "2001::");
        assert!(found[1].domain.is_empty() && !found[1].over_udp);
    }
}
