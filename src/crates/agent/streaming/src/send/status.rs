// SPDX-License-Identifier: GPL-3.0-or-later
//! What the API and the charts about this daemon show of streaming.

use std::collections::BTreeMap;

use nd_base::Seconds;
use nd_stream_proto::{Capabilities, handshake::HandshakeReason};
use parking_lot::Mutex;

use super::{connect::Ends, parents::ParentStatus};

/// The state of the stream of one host, as the chart of outgoing connections names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum State {
    /// Not sent at all.
    Disabled,
    /// It waits before the next try.
    Offline,
    /// It waits for its turn to connect.
    Pending,
    Connecting,
    /// No parent may ever get this host.
    NoDestination,
    /// No parent could be reached in the last try.
    Failed,
    /// Connected, no chart is defined yet.
    Waiting,
    Replicating,
    Running,
}

impl State {
    /// `status` of a stream in the API.
    pub const fn api_name(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Replicating => "replicating",
            Self::Running | Self::Waiting => "online",
            Self::Offline
            | Self::Pending
            | Self::Connecting
            | Self::NoDestination
            | Self::Failed => "offline",
        }
    }
    pub const fn is_connected(self) -> bool {
        matches!(self, Self::Waiting | Self::Replicating | Self::Running)
    }
}

/// Bytes sent since the host exists, after compression. Kinds that were compressed together share the result by size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TrafficBytes {
    pub data: u64,
    pub metadata: u64,
    pub functions: u64,
    pub replication: u64,
}

#[derive(Clone, Debug)]
pub struct Status {
    pub state: State,
    pub since: Seconds,
    /// Why it is in this state.
    pub reason: HandshakeReason,
    /// Connections so far.
    pub connections: u32,
    /// Agents between the origin and the parent.
    pub hops: i16,
    /// None for a local socket and when not connected.
    pub ends: Option<Ends>,
    /// The entry of the configuration.
    pub destination: String,
    pub tls: bool,
    /// Those of the connection; empty without one.
    pub capabilities: Capabilities,
    /// Charts that replicate, and all that were defined.
    pub replicating: nd_model::Replicating,
    pub traffic: TrafficBytes,
    pub parents: Vec<ParentStatus>,
    /// Bytes that wait to be sent, and how many may.
    pub buffer: (usize, usize),
}

/// How often attempts and connections ended, by reason.
#[derive(Debug, Default)]
pub(crate) struct Reasons(Mutex<BTreeMap<HandshakeReason, u64>>);

impl Reasons {
    pub fn count(&self, reason: HandshakeReason) {
        *self.0.lock().entry(reason).or_default() += 1;
    }
    pub fn all(&self) -> Vec<(HandshakeReason, u64)> {
        let all = self.0.lock();
        all.iter()
            .map(|(reason, count)| (*reason, *count))
            .collect()
    }
}
