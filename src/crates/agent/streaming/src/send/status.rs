// SPDX-License-Identifier: GPL-3.0-or-later
//! What the API and the charts about this daemon show of streaming.

use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicU64, Ordering},
};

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

/// Bytes sent on the current connection, after compression. Kinds that were compressed together share the result by size.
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
    /// Bytes from the parent since the host exists.
    pub received: u64,
    pub parents: Vec<ParentStatus>,
    /// Bytes that wait to be sent, and how many may.
    pub buffer: (usize, usize),
}

/// Of all hosts, since the daemon started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// Connections that were tried, to carry the samples of a host.
    pub connection_attempts: u64,
    /// Requests to `/api/v3/stream_info` of parents.
    pub info_requests: u64,
    /// Bytes from parents, but for the answers to these requests.
    pub received: u64,
    /// Queries of dimensions for the history that parents asked for, the points that they read, and the samples
    /// that the answers hold.
    pub replication_queries: u64,
    pub replication_points_read: u64,
    pub replication_points_generated: u64,
}

/// More than there are reasons.
const REASONS: usize = 64;

#[derive(Debug)]
pub(crate) struct LiveCounters {
    pub connection_attempts: AtomicU64,
    pub info_requests: AtomicU64,
    /// By the number of the reason, without its sign.
    info_failures: [AtomicU64; REASONS],
    pub received: AtomicU64,
    pub replication_queries: AtomicU64,
    pub replication_points_read: AtomicU64,
    pub replication_points_generated: AtomicU64,
}

impl Default for LiveCounters {
    fn default() -> Self {
        Self {
            connection_attempts: AtomicU64::new(0),
            info_requests: AtomicU64::new(0),
            info_failures: [const { AtomicU64::new(0) }; REASONS],
            received: AtomicU64::new(0),
            replication_queries: AtomicU64::new(0),
            replication_points_read: AtomicU64::new(0),
            replication_points_generated: AtomicU64::new(0),
        }
    }
}

impl LiveCounters {
    pub fn now(&self) -> Counters {
        let get = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        Counters {
            connection_attempts: get(&self.connection_attempts),
            info_requests: get(&self.info_requests),
            received: get(&self.received),
            replication_queries: get(&self.replication_queries),
            replication_points_read: get(&self.replication_points_read),
            replication_points_generated: get(&self.replication_points_generated),
        }
    }
    pub fn info_failed(&self, reason: HandshakeReason) {
        if let Some(count) = self.info_failures.get(reason.0.unsigned_abs() as usize) {
            count.fetch_add(1, Ordering::Relaxed);
        }
    }
    pub fn info_failures(&self) -> Vec<(HandshakeReason, u64)> {
        (0..)
            .zip(&self.info_failures)
            .map(|(number, count)| (HandshakeReason(-number), count.load(Ordering::Relaxed)))
            .filter(|(_, count)| *count > 0)
            .collect()
    }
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
