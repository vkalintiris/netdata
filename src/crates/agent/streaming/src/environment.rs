// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::Arc;

use nd_base::Seconds;
use nd_functions::{Functions, HostFunctions};
use nd_model::Host;
use uuid::Uuid;

/// This daemon, as the other agents of a path see it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Agent {
    /// None while it is not claimed.
    pub claim_id: Option<Uuid>,
    pub is_cloud_online: bool,
    pub started: Seconds,
    /// How long it needs to start and to stop. Parents and children wait so long when it restarts.
    pub start_time_ms: u32,
    pub shutdown_time_ms: u32,
}

/// What this daemon does for a host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Features {
    pub health: bool,
    /// Anomalies of the host are known: machine learning runs for it here or in a child.
    pub ml: bool,
}

/// Where the function calls of a parent go.
#[derive(Clone)]
pub struct HostCalls {
    pub service: Arc<Functions>,
    pub host: Arc<HostFunctions>,
}

/// What streaming needs from the rest of the daemon. The methods must not wait.
#[expect(unused_variables, reason = "the names document the arguments")]
pub trait Environment: Send + Sync + 'static {
    fn agent(&self) -> Agent;
    fn features(&self, host: &Host) -> Features {
        Features::default()
    }
    fn calls(&self, host: &Host) -> Option<HostCalls> {
        None
    }
    /// False while something more urgent reads the storage: backfilling, or queries of users. Replication pauses.
    fn may_replicate(&self) -> bool {
        true
    }
    /// The parent knows the node id of the host, and [`Host::node_id`] has it now. `url` is the Cloud of the parent, for the
    /// dashboard of an agent that is not connected itself.
    fn node_id_adopted(&self, host: &Arc<Host>, url: &str) {}
    /// The child that sends us the host must get the path again, or the node id: `stream_path_send_to_child()` and
    /// `stream_receiver_send_node_and_claim_id_to_child()` in C.
    fn tell_child(&self, host: &Arc<Host>, news: News) {}
}

/// What changed for the child of a host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum News {
    Path,
    NodeId,
}
