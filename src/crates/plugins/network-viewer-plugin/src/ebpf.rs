// SPDX-License-Identifier: GPL-3.0-or-later
//! What the eBPF plugin (`ebpf-go.plugin`) counts about sockets and DNS, when it runs and does so.

use std::collections::HashMap;

#[cfg(target_os = "linux")]
use ebpf_shm::{DnsQuery, Process, Segment, Sockets};

/// Per second, over the last interval of the eBPF plugin: bytes sent and received over TCP, calls that send and receive
/// over TCP, retransmissions, calls that send and receive over UDP, sockets closed, connections over IPv4 and over IPv6.
pub type Rates = [u64; 10];

/// The rates by process. Empty when the eBPF plugin does not run or does not look at sockets.
#[derive(Default)]
pub struct SocketRates(HashMap<u32, Rates>);

impl SocketRates {
    /// Zeros when nothing is known.
    pub fn of(&self, pid: u32) -> Rates {
        self.0.get(&pid).copied().unwrap_or_default()
    }

    #[cfg(target_os = "linux")]
    pub fn read() -> Self {
        match Segment::<Process>::system().refresh() {
            Some(found) if found.header.has_sockets() => {
                let rates = found.rows.iter().map(|row| (row.pid, rates(&row.sockets)));
                Self(rates.collect())
            }
            _ => Self::default(),
        }
    }
}

#[cfg(target_os = "linux")]
fn rates(sockets: &Sockets) -> Rates {
    let every = u64::from(sockets.update_every.max(1));
    [
        sockets.bytes_sent,
        sockets.bytes_received,
        sockets.tcp_sent,
        sockets.tcp_received,
        sockets.retransmitted,
        sockets.udp_sent,
        sockets.udp_received,
        sockets.closed,
        sockets.connections_v4,
        sockets.connections_v6,
    ]
    .map(|count| count.saturating_add(every / 2) / every)
}

/// None when the eBPF plugin does not run or does not look at DNS.
#[cfg(target_os = "linux")]
pub fn dns_queries() -> Option<Vec<DnsQuery>> {
    let mut segment = Segment::<DnsQuery>::system();
    segment.refresh().map(|found| found.rows.to_vec())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn numbers_of_an_interval_become_rates() {
        let sockets = Sockets {
            bytes_sent: 15,
            bytes_received: 25,
            tcp_sent: 35,
            tcp_received: 45,
            retransmitted: 55,
            udp_sent: 65,
            udp_received: 75,
            closed: 85,
            connections_v4: 95,
            connections_v6: 104,
            update_every: 10,
        };
        // rounded, not cut
        assert_eq!(rates(&sockets), [2, 3, 4, 5, 6, 7, 8, 9, 10, 10]);
    }
}
