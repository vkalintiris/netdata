//! The node's table of the hosts its agent receives by streaming, and the
//! router the link manager asks with it.
//!
//! The events' task is the only writer: it applies a `Nodes` frame of
//! changes, or swaps in a whole set it built aside. Readers are the router
//! (asked by the manager's callers and by the serving side of every link) and
//! whoever asks the node for a copy. The lock is never held across an await
//! and nothing else is called while it is held.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

/// One host the agent receives by streaming.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    /// The host's machine GUID, in lower case.
    pub machine_guid: String,
    /// The machine GUID of the agent that sends the host's stream to this
    /// node's agent, in lower case: the next hop toward the host. `None` when
    /// the sender did not say.
    pub via: Option<String>,
    /// 1 for a direct child's own host; more for a host that came through
    /// other agents.
    pub hops: u32,
}

/// What the table keeps per host; the key is the host's machine GUID.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    via: Option<String>,
    hops: u32,
}

type Map = HashMap<String, Entry>;

/// The table, shared by the events' task, the router and the node's handle.
#[derive(Debug, Default)]
pub(crate) struct Table {
    hosts: Mutex<Map>,
}

impl Table {
    fn lock(&self) -> MutexGuard<'_, Map> {
        self.hosts.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A copy of the table, sorted by machine GUID.
    pub(crate) fn hosts(&self) -> Vec<Host> {
        let mut hosts = Vec::new();
        {
            let map = self.lock();
            for (machine_guid, entry) in map.iter() {
                hosts.push(Host {
                    machine_guid: machine_guid.clone(),
                    via: entry.via.clone(),
                    hops: entry.hops,
                });
            }
        }

        hosts.sort_by(|a, b| a.machine_guid.cmp(&b.machine_guid));
        hosts
    }

    fn next_hop(&self, target: &str) -> Option<String> {
        self.lock().get(target)?.via.clone()
    }

    fn apply(&self, changes: &[netdata_engine_channel::NodeChange]) {
        apply(&mut self.lock(), changes);
    }

    fn replace(&self, set: Map) {
        *self.lock() = set;
    }
}

fn apply(map: &mut Map, changes: &[netdata_engine_channel::NodeChange]) {
    for change in changes {
        let machine_guid = change.machine_guid.to_ascii_lowercase();
        match &change.state {
            netdata_engine_channel::NodeState::Present { via, hops } => {
                let entry = Entry {
                    via: via.as_ref().map(|via| via.to_ascii_lowercase()),
                    hops: *hops,
                };
                map.insert(machine_guid, entry);
            }
            netdata_engine_channel::NodeState::Gone => {
                map.remove(&machine_guid);
            }
        }
    }
}

/// What the events' task does with the table across attachments.
#[derive(Debug)]
pub(crate) struct Writer {
    table: Arc<Table>,
    // The whole set of the current attachment, until its last frame arrives.
    building: Option<Map>,
}

impl Writer {
    pub(crate) fn new(table: Arc<Table>) -> Writer {
        Writer {
            table,
            building: None,
        }
    }

    /// The agent sends the whole set again after every attachment; the table
    /// in use stays until that set is complete, and a set an earlier
    /// attachment left unfinished is dropped.
    pub(crate) fn on_attached(&mut self) {
        self.building = Some(Map::new());
    }

    /// The router for the manager of node `local`, reading this table.
    pub(crate) fn router(&self, local: &str) -> HostsRouter {
        HostsRouter::new(self.table.clone(), local)
    }

    pub(crate) fn on_nodes(&mut self, nodes: &netdata_engine_channel::Nodes) {
        let Some(building) = &mut self.building else {
            self.table.apply(&nodes.changes);
            return;
        };

        apply(building, &nodes.changes);
        if nodes.complete
            && let Some(set) = self.building.take()
        {
            tracing::debug!(hosts = set.len(), "the table of received hosts is replaced");
            self.table.replace(set);
        }
    }
}

/// The router the node gives its link manager: the next hop of a host the
/// agent receives, when the agent knows it, and the list of those hosts.
pub(crate) struct HostsRouter {
    table: Arc<Table>,
    // This node's machine GUID, in lower case: never a target to pass on.
    local: String,
}

impl HostsRouter {
    pub(crate) fn new(table: Arc<Table>, local: &str) -> HostsRouter {
        HostsRouter {
            table,
            local: local.to_ascii_lowercase(),
        }
    }
}

impl netdata_engine_link::Router for HostsRouter {
    fn next_hop(&self, target: &str) -> Option<String> {
        if target == self.local {
            return None;
        }
        self.table.next_hop(target)
    }

    /// The table, sorted by machine GUID, without this node.
    fn below(&self) -> Vec<netdata_engine_link::NodeBelow> {
        let mut below = Vec::new();

        for host in self.table.hosts() {
            if host.machine_guid == self.local {
                continue;
            }
            below.push(netdata_engine_link::NodeBelow {
                machine_guid: host.machine_guid,
                next_hop: host.via,
            });
        }
        below
    }
}
