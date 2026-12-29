// SPDX-License-Identifier: GPL-3.0-or-later
//! The nodes a request can be about.

use std::sync::Arc;

use uuid::Uuid;

/// The node a request is for. Handlers that need more look it up by its machine GUID in what they were given.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Host {
    pub machine_guid: Uuid,
    /// What Netdata Cloud calls it.
    pub node_id: Option<Uuid>,
    /// Its registry hostname.
    pub hostname: String,
    /// It is the agent itself, not a child or a virtual node.
    pub local: bool,
}

/// The nodes of the daemon. Names are compared exactly; the web server retries a GUID in lower case.
pub trait Hosts: Send + Sync + 'static {
    fn localhost(&self) -> Arc<Host>;
    fn by_guid(&self, guid: &str) -> Option<Arc<Host>>;
    fn by_node_id(&self, node_id: &str) -> Option<Arc<Host>>;
    fn by_hostname(&self, hostname: &str) -> Option<Arc<Host>>;
    /// Every node, the agent first.
    fn all(&self) -> Vec<Arc<Host>>;
}
