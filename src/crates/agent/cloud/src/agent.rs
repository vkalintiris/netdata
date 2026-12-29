// SPDX-License-Identifier: GPL-3.0-or-later
//! What the crate needs from the rest of the daemon: facts about it and its nodes, and the queries
//! Cloud sends.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use uuid::Uuid;

/// What the capabilities of the Agent depend on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AgentCapabilities {
    pub ml_capable: bool,
    /// Of the local node.
    pub ml_enabled: bool,
    pub metric_correlations_version: u32,
    /// Of the local node.
    pub health_enabled: bool,
}

/// What the capabilities of one node depend on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NodeCapabilities {
    pub ml_enabled: bool,
    pub health_enabled: bool,
    /// The local node, or a child whose stream carries functions.
    pub functions: bool,
    /// The local node, or a child with dynamic configuration.
    pub dyncfg: bool,
}

/// What a streaming parent told the local node.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Parent {
    pub claim_id: Option<Uuid>,
    /// The stream to the parent is ready, carries node ids, and the local node has one: the node
    /// is in Cloud through the parent.
    pub indirect: bool,
}

/// The alert streaming state of a node, for `aclk-state`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AlertSync {
    pub updates: bool,
    pub checkpoints: u64,
    pub alerts: u64,
    pub snapshots: u64,
    pub version: u64,
}

/// One node, for `aclk-state`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NodeReport {
    pub hostname: String,
    pub machine_guid: String,
    /// The claim id of a child, as `rrdhost_claim_id_get()` gives it. Ignored for the local node.
    pub claim_id: Option<Uuid>,
    pub node_id: Option<Uuid>,
    pub hops: i32,
    pub local: bool,
    /// A child is streaming to us now.
    pub receiver_connected: bool,
    pub alerts: Option<AlertSync>,
}

/// The daemon as the Cloud connection sees it. Methods are called from async tasks and must not
/// block for long.
pub trait Agent: Send + Sync + 'static {
    fn capabilities(&self) -> AgentCapabilities;

    /// The node id Cloud gave the local node.
    fn local_node_id(&self) -> Option<Uuid>;

    fn parent(&self) -> Parent {
        Parent::default()
    }

    fn nodes(&self) -> Vec<NodeReport>;

    /// The claiming state was loaded: forget node ids of another claim and store the claim id
    /// (`invalidate_node_instances()`, `metaqueue_store_claim_id()`).
    fn claim_id_changed(&self, claim_id: Option<Uuid>);

    /// A reload was asked for: update the registry's Cloud base URL and send the claim id to the
    /// streaming parent.
    fn claiming_reloaded(&self) {}

    /// An MQTT packet was acknowledged, for the latency chart.
    fn message_acked(&self, _latency: Duration) {}
}

/// What the executor of a query is told about it.
#[derive(Debug, Clone)]
pub struct QueryControl {
    pub(crate) cancelled: Arc<AtomicBool>,
    pub(crate) deadline: Option<Instant>,
    pub(crate) scope: crate::Scope,
}

impl QueryControl {
    /// Cloud cancelled the query, or the Agent is stopping.
    pub fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    /// When Cloud stops waiting. `None` when it set no timeout.
    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// Which part of the API Cloud may use (`[cloud] scope`).
    pub fn scope(&self) -> crate::Scope {
        self.scope
    }
}

/// The answer to a query, ready to send.
#[derive(Debug, Clone, Default)]
pub struct HttpReply {
    pub code: u16,
    /// The HTTP response header, ending with its empty line.
    pub head: Vec<u8>,
    /// Already compressed, if `head` says so.
    pub body: Vec<u8>,
}

/// Runs the HTTP requests Cloud sends, as the Cloud identity of the web server. Called on a
/// blocking thread.
pub trait QueryExecutor: Send + Sync + 'static {
    fn execute(&self, request: &[u8], control: &QueryControl) -> HttpReply;
}
