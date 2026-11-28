//! Where a call that names another node goes: the router a manager asks, and
//! what the serving side of a link needs from its manager to pass a call on.

use crate::LinkChannel;

/// The route toward the nodes below this one. A manager asks it for the next
/// hop of a call that names a node it has no link to.
pub trait Router: Send + Sync + 'static {
    /// The machine GUID of the neighbour below this node that is the next hop
    /// toward `target`; `None` when `target` is not below this node or its
    /// next hop is not known. `target` is in lower case.
    fn next_hop(&self, target: &str) -> Option<String>;
}

/// A router that knows no node.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoRoutes;

impl Router for NoRoutes {
    fn next_hop(&self, _target: &str) -> Option<String> {
        None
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
