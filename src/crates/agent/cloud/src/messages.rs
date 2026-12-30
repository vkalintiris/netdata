// SPDX-License-Identifier: GPL-3.0-or-later
//! What Cloud asks of the daemon, and what the daemon tells Cloud.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use nd_cloud_proto::{
    Collector, ContextsCheckpoint, ContextsSnapshot, ContextsUpdated, CreateNodeInstance,
    CreateNodeInstanceResult, Function, MachineLearningInfo, NodeInfo, NodeInstanceConnection,
    SendAlarmCheckpoint, SendAlarmConfiguration, StartAlarmStreaming, StopStreamingContexts,
    Timeval, TxMessage, UpdateNodeCollectors, UpdateNodeInfo, UpdateNodeInstanceManifest,
};
use tokio::sync::mpsc::{self, error::TryRecvError};
use uuid::Uuid;

use crate::agent::{AgentCapabilities, NodeCapabilities};
use crate::capas;

/// A command of Cloud for the higher layers. Queries, disconnect requests and cancellations are
/// handled inside the crate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inbound {
    /// Cloud gave a node its id.
    CreateNodeInstanceResult(CreateNodeInstanceResult),
    /// Send the state of every node again.
    SendNodeInstances,
    StartAlarmStreaming(StartAlarmStreaming),
    /// Also stands for `SendAlarmSnapshot`, as version 0.
    SendAlarmCheckpoint(SendAlarmCheckpoint),
    SendAlarmConfiguration(SendAlarmConfiguration),
    ContextsCheckpoint(ContextsCheckpoint),
    StopStreamingContexts(StopStreamingContexts),
}

/// The commands of Cloud in the order they came. What waits here is limited in memory
/// (`Config::inbound_limit`).
pub struct Commands {
    pub(crate) queue: mpsc::UnboundedReceiver<(Inbound, usize)>,
    pub(crate) waiting: Arc<AtomicUsize>,
}

impl Commands {
    /// Cancel safe. `None` when the `Cloud` is gone.
    pub async fn recv(&mut self) -> Option<Inbound> {
        let next = self.queue.recv().await?;
        Some(self.take(next))
    }

    pub fn try_recv(&mut self) -> Result<Inbound, TryRecvError> {
        let next = self.queue.try_recv()?;
        Ok(self.take(next))
    }

    fn take(&self, (command, size): (Inbound, usize)) -> Inbound {
        self.waiting.fetch_sub(size, Ordering::Relaxed);
        command
    }
}

/// A message for Cloud. The claim id, the session, the time and the capabilities are filled in
/// when it is sent; alerts and the builders (`ContextsSnapshot`, `ContextsUpdated`) carry
/// the claim id they were made with.
#[derive(Debug, Clone)]
#[expect(
    clippy::large_enum_variant,
    reason = "one lives for a moment, on the stack"
)]
pub enum Outbound<'a> {
    /// A node Cloud has no id for yet.
    CreateNodeInstance {
        machine_guid: &'a str,
        hostname: &'a str,
        hops: i32,
    },
    NodeConnection {
        node_id: Uuid,
        live: bool,
        queryable: bool,
        hops: i32,
        capabilities: NodeCapabilities,
    },
    NodeInfo {
        node_id: Uuid,
        machine_guid: &'a str,
        child: bool,
        info: NodeInfo<'a>,
        capabilities: NodeCapabilities,
    },
    NodeCollectors {
        node_id: Uuid,
        collectors: &'a [Collector<'a>],
    },
    /// The functions of a node. Older Clouds have no topic for it.
    NodeManifest {
        node_id: Uuid,
        functions: &'a [Function<'a>],
    },
    /// About alerts. Health encodes them itself: an event, all alerts of a node, a definition.
    Alert {
        message: TxMessage,
        payload: Vec<u8>,
    },
    ContextsSnapshot(ContextsSnapshot),
    ContextsUpdated(ContextsUpdated),
}

/// Why a message was not sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SendError {
    #[error("not connected to Netdata Cloud")]
    Offline,
    #[error("Netdata Cloud gave no topic for this message")]
    NoTopic,
    /// Never send it again.
    #[error("the message is too big for the server")]
    TooBig,
    /// Cloud is slow: try again later.
    #[error("the send buffer is full")]
    Busy,
}

impl From<nd_mqtt::PublishError> for SendError {
    fn from(error: nd_mqtt::PublishError) -> Self {
        use nd_mqtt::PublishError as E;
        match error {
            E::Offline | E::Disconnecting => Self::Offline,
            E::InvalidTopic => Self::NoTopic,
            E::TooBig => Self::TooBig,
            E::BufferFull => Self::Busy,
        }
    }
}

pub(crate) struct SendContext<'a> {
    pub(crate) claim_id: &'a str,
    pub(crate) session_id: u64,
    pub(crate) now: Timeval,
    pub(crate) agent: AgentCapabilities,
}

impl Outbound<'_> {
    pub(crate) fn encode(self, c: &SendContext<'_>) -> (TxMessage, Vec<u8>) {
        let claim_id = c.claim_id.as_bytes();
        match self {
            Self::CreateNodeInstance {
                machine_guid,
                hostname,
                hops,
            } => (
                TxMessage::CreateNodeInstance,
                CreateNodeInstance {
                    claim_id,
                    machine_guid: machine_guid.as_bytes(),
                    hostname: hostname.as_bytes(),
                    hops,
                }
                .encode(),
            ),
            Self::NodeConnection {
                node_id,
                live,
                queryable,
                hops,
                capabilities,
            } => (
                TxMessage::UpdateNodeInstanceConnection,
                NodeInstanceConnection {
                    claim_id,
                    node_id: node_id.to_string().as_bytes(),
                    live,
                    queryable,
                    session_id: c.session_id as i64,
                    hops,
                    updated_at: c.now,
                    capabilities: &capas::node(&c.agent, &capabilities),
                }
                .encode(),
            ),
            Self::NodeInfo {
                node_id,
                machine_guid,
                child,
                info,
                capabilities,
            } => (
                TxMessage::UpdateNodeInfo,
                UpdateNodeInfo {
                    node_id: node_id.to_string().as_bytes(),
                    claim_id,
                    data: info,
                    updated_at: c.now,
                    machine_guid: machine_guid.as_bytes(),
                    child,
                    // what we do for the node; `info` has what it says of itself
                    ml_info: MachineLearningInfo {
                        ml_capable: c.agent.ml_capable,
                        ml_enabled: capabilities.ml_enabled,
                    },
                    node_capabilities: &capas::agent(&c.agent),
                    node_instance_capabilities: &capas::node(&c.agent, &capabilities),
                }
                .encode(),
            ),
            Self::NodeCollectors {
                node_id,
                collectors,
            } => (
                TxMessage::UpdateNodeCollectors,
                UpdateNodeCollectors {
                    claim_id,
                    node_id: node_id.to_string().as_bytes(),
                    collectors,
                }
                .encode(),
            ),
            Self::NodeManifest { node_id, functions } => (
                TxMessage::UpdateNodeInstanceManifest,
                UpdateNodeInstanceManifest {
                    node_id: node_id.to_string().as_bytes(),
                    claim_id,
                    updated_at: c.now,
                    functions,
                }
                .encode(),
            ),
            Self::Alert { message, payload } => (message, payload),
            Self::ContextsSnapshot(m) => (TxMessage::ContextsSnapshot, m.encode()),
            Self::ContextsUpdated(m) => (TxMessage::ContextsUpdated, m.encode()),
        }
    }
}
