// SPDX-License-Identifier: GPL-3.0-or-later
//! What happens to nodes in this agent, from the hooks of its subsystems. All of it only leaves marks for the thread of
//! [`Nodes::run`], and may be called while the subsystems hold their locks.

use std::sync::Arc;
use std::time::Duration;

use nd_metadata::Write;
use nd_model::Host;

use crate::Nodes;
use crate::board::{Farewell, SETTLE, SOON, What};

/// A child that connects begins with a replication.
const AFTER_CONNECT: Duration = Duration::from_millis(300);
/// Plugins need a moment after the start until they have something to tell.
const LOCAL_AFTER_START: Duration = Duration::from_secs(5);
const AFTER_COMMAND: Duration = Duration::from_secs(1);

/// The events. Their names are those of the hooks where there are some.
impl Nodes {
    pub(crate) fn start_local(&self, local: &Host) {
        self.mark(|board, now| {
            let node = board.node(local.machine_guid);
            node.set(What::Info, now + LOCAL_AFTER_START);
        });
    }

    /// The description or the labels are new. From the hook of the model with this name.
    pub fn host_changed(&self, host: &Host) {
        self.mark(|board, now| {
            let node = board.node(host.machine_guid);
            // the first message about this agent waits for its plugins
            if !host.is_localhost || node.labels_sent.is_some() {
                node.arm(What::Info, now + SOON);
            }
        });
    }

    /// The user changed the node, for example made it ephemeral: Cloud hears of it although the node is offline.
    pub fn host_changed_by_user(&self, host: &Host) {
        self.mark(|board, now| {
            let node = board.node(host.machine_guid);
            node.info_is_wanted = true;
            node.arm(What::Info, now + SOON);
        });
    }

    /// The contexts of a stored host were loaded.
    pub fn contexts_loaded(&self, host: &Host) {
        self.mark(|board, now| {
            board.node(host.machine_guid).arm(What::Info, now + SETTLE);
        });
    }

    /// A child is attached to its host.
    pub fn child_connected(&self, host: &Host) {
        self.mark(|board, now| {
            let node = board.node(host.machine_guid);
            node.is_unregistered = false;
            node.is_told_to_wait = false;
            node.set(What::State, now + AFTER_CONNECT);
            node.arm(What::Info, now + SOON);
        });
    }

    /// The child is gone. It may only restart, so Cloud hears of it after `delay`, unless the child is back by then.
    pub fn child_disconnected(&self, host: &Host, delay: Duration) {
        self.mark(|board, now| {
            let node = board.node(host.machine_guid);
            node.set(What::State, now + delay);
            node.arm(What::Manifest, now + SETTLE);
        });
    }

    /// Cloud hears of the state of the node after `delay`, whatever it is by then. For virtual nodes that begin to be
    /// collected, become stale or come back.
    pub fn tell_state(&self, host: &Host, delay: Duration) {
        self.mark(|board, now| {
            let node = board.node(host.machine_guid);
            node.is_unregistered = false;
            node.set(What::State, now + delay);
        });
    }

    /// Functions came or went.
    pub fn functions_changed(&self, host: &Host) {
        self.mark(|board, now| {
            board
                .node(host.machine_guid)
                .arm(What::Manifest, now + SETTLE);
        });
    }

    /// The host has no charts and no functions any more. From the hook of the model with this name.
    pub fn host_archiving(&self, host: &Host) {
        self.functions_changed(host);
    }

    /// From the hook of the model with this name. Cloud hears of it, unless the host only gets another storage.
    pub fn host_removed(&self, host: &Arc<Host>, replaced: bool) {
        if !replaced {
            self.unregister(host);
            self.board.lock().remove(&host.machine_guid);
        }
    }

    /// Cloud forgets the node, and the agent the node id. The host can stay: it is registered again when a child connects.
    /// True when Cloud knew it. Without a connection it hears of it with the next one.
    pub fn unregister(&self, host: &Arc<Host>) -> bool {
        if host.is_localhost {
            return false;
        }
        let Some(node_id) = host.node_id.load_full() else {
            return false;
        };
        // the label tells Cloud to delete the node. Labels of others stay as they are there: the child may be with another
        // parent now
        let is_wanted = {
            let mut board = self.board.lock();
            let node = board.node(host.machine_guid);
            node.is_unregistered = true;
            std::mem::take(&mut node.info_is_wanted)
        };
        if host.info().ephemeral || is_wanted {
            let _ = self.send_info(host);
        }
        let farewell = Farewell {
            node_id: *node_id,
            hops: self.status(host).hops.into(),
            claim: *self.claim.lock(),
        };
        self.set_node_id(host, None);
        self.daemon.store(Write::UnregisterNode(host.machine_guid));
        if self.send_farewell(&farewell).is_err() {
            self.mark(|board, _| board.farewells.push(farewell));
        }
        true
    }

    /// `netdatacli update-node-info`: does it, and gives the answer.
    pub fn update_node_info(&self) -> String {
        let is_online = self.line().is_some_and(|line| line.link().online);
        match self.hosts().and_then(|hosts| hosts.localhost()) {
            Some(local) if is_online => {
                self.tell_state(&local, AFTER_COMMAND);
                let hostname = local.info().hostname.clone();
                format!("Node info update scheduled for \"{hostname}\"")
            }
            _ => "Agent is not connected to Netdata Cloud".into(),
        }
    }
}
