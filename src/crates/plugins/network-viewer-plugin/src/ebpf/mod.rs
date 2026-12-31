// SPDX-License-Identifier: GPL-3.0-or-later
//! What the eBPF plugin (`ebpf-go.plugin`) counts about sockets and DNS, when it runs and does so.
//!
//! It publishes in two segments of shared memory: `sockets` has a row for each process, `dns` one for each query. `segment`
//! reads either of them.

#[cfg(target_os = "linux")]
pub mod dns;
#[cfg(target_os = "linux")]
mod segment;
#[cfg(target_os = "linux")]
pub mod sockets;

use std::collections::HashMap;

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
}

/// Numbers in the bytes of a segment. What is beyond the end is zero.
#[cfg(target_os = "linux")]
struct Bytes<'a>(&'a [u8]);

#[cfg(target_os = "linux")]
impl Bytes<'_> {
    fn array<const N: usize>(&self, at: usize) -> [u8; N] {
        let found = self.0.get(at..).and_then(|rest| rest.first_chunk());
        found.copied().unwrap_or([0; N])
    }
    fn u8(&self, at: usize) -> u8 {
        u8::from_ne_bytes(self.array(at))
    }
    fn u16(&self, at: usize) -> u16 {
        u16::from_ne_bytes(self.array(at))
    }
    fn u32(&self, at: usize) -> u32 {
        u32::from_ne_bytes(self.array(at))
    }
    fn u64(&self, at: usize) -> u64 {
        u64::from_ne_bytes(self.array(at))
    }
}
