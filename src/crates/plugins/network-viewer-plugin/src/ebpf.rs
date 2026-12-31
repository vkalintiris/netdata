// SPDX-License-Identifier: GPL-3.0-or-later
//! What the eBPF plugin counts about the sockets of processes, on systems that have one.

use std::collections::HashMap;

/// Per second, over the last interval of the eBPF plugin: bytes sent and received over TCP, calls that send and receive
/// over TCP, retransmissions, calls that send and receive over UDP, sockets closed, connections over IPv4 and over IPv6.
pub type Rates = [u64; 10];

/// The rates by process.
#[derive(Default)]
pub struct SocketRates(pub HashMap<u32, Rates>);

impl SocketRates {
    /// Zeros when nothing is known.
    pub fn of(&self, pid: u32) -> Rates {
        self.0.get(&pid).copied().unwrap_or_default()
    }
}
