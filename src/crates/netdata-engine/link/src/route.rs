//! Where a call that names another node goes: the router a manager asks, and
//! what the serving side of a link needs from its manager to pass a call on.

use crate::LinkChannel;

/// One node below this one, as the router knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeBelow {
    /// The node's machine GUID, in lower case.
    pub machine_guid: String,
    /// The machine GUID of the neighbour below this node that is the next
    /// hop toward the node, in lower case; `None` when it is not known. A
    /// direct child is its own next hop.
    pub next_hop: Option<String>,
}

/// The route toward the nodes below this one. A manager asks it for the next
/// hop of a call that names a node it has no link to.
pub trait Router: Send + Sync + 'static {
    /// The machine GUID of the neighbour below this node that is the next hop
    /// toward `target`; `None` when `target` is not below this node or its
    /// next hop is not known. `target` is in lower case.
    fn next_hop(&self, target: &str) -> Option<String>;

    /// Every node below this one, with its next hop when known. A service
    /// that asks its direct children uses it to name the nodes behind a
    /// child that did not answer.
    fn below(&self) -> Vec<NodeBelow>;
}

/// A router that knows no node.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoRoutes;

impl Router for NoRoutes {
    fn next_hop(&self, _target: &str) -> Option<String> {
        None
    }

    fn below(&self) -> Vec<NodeBelow> {
        Vec::new()
    }
}

/// What the serving side of a link asks its manager. A link made without a
/// manager has none, and passes nothing on.
pub(crate) trait Hops: Send + Sync {
    /// The router's next hop toward `target`, in lower case.
    fn next_hop(&self, target: &str) -> Option<String>;

    /// The channel of the link `machine_guid` dialled to this engine, if one
    /// is open. A passed call goes down, never on the link this engine
    /// dialled.
    fn channel(&self, machine_guid: &str) -> Option<LinkChannel>;
}
