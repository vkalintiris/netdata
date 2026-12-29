// SPDX-License-Identifier: GPL-3.0-or-later
//! What the daemon tells the functions about the subsystems that the model does not know.

use std::sync::Arc;

use nd_base::Seconds;
use nd_model::Host;
use nd_stream_proto::path::PathEntry;
use nd_streaming::{receive, send};

/// How many alerts of a host are in each state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Alerts {
    pub critical: u64,
    pub warning: u64,
    pub clear: u64,
}

/// Health monitoring of a host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Health {
    #[default]
    Disabled,
    /// Some charts have no alerts yet.
    Initializing,
    Online(Alerts),
}

/// What anomaly detection counts for a host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MlMetrics {
    pub anomalous: u64,
    pub normal: u64,
    pub trained: u64,
    pub pending: u64,
    pub silenced: u64,
}

pub trait Facts: Send + Sync + 'static {
    /// When the daemon started.
    fn started(&self) -> Seconds;
    fn health(&self, host: &Arc<Host>) -> Health;
    /// `None` when anomaly detection does not run for the host, here or in its child.
    fn ml(&self, host: &Arc<Host>) -> Option<MlMetrics>;
}

/// The streaming state of the hosts.
pub trait Streams: Send + Sync + 'static {
    /// The stream of a host to a parent: `nd_streaming::send::Sender::status`.
    fn outbound(&self, host: &Arc<Host>) -> Option<send::Status>;
    /// The stream of a host from a child: `nd_streaming::receive::Receivers::status`.
    fn inbound(&self, host: &Arc<Host>) -> Option<receive::Status>;
    /// The stored path of a host, ordered by hops, without what this agent adds when it sends it.
    fn path(&self, host: &Arc<Host>) -> Vec<PathEntry>;
}

/// [`Streams`] of a daemon.
pub struct Streaming {
    pub sender: Arc<send::Sender>,
    pub receivers: Arc<receive::Receivers>,
}

impl Streams for Streaming {
    fn outbound(&self, host: &Arc<Host>) -> Option<send::Status> {
        self.sender.status(host)
    }
    fn inbound(&self, host: &Arc<Host>) -> Option<receive::Status> {
        self.receivers.status(host)
    }
    fn path(&self, host: &Arc<Host>) -> Vec<PathEntry> {
        // `link` makes the state of a stream for a host that has none, and then there is no path either.
        if self.sender.status(host).is_none() {
            return Vec::new();
        }
        self.sender.link(host).path(|path| path.entries().to_vec())
    }
}
