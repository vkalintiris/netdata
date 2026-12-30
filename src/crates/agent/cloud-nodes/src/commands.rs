// SPDX-License-Identifier: GPL-3.0-or-later
//! What Cloud asks for, but queries.

use std::sync::Arc;
use std::time::Duration;

use nd_cloud::Inbound;
use nd_metadata::Write;
use nd_model::Host;
use netdata_health_engine::cloud::Request;
use uuid::Uuid;

use crate::Nodes;
use crate::board::{SETTLE, What};

const STATE_AFTER_ID: Duration = Duration::from_secs(1);

/// None for something else, and for the null UUID.
fn id(text: &str) -> Option<Uuid> {
    Uuid::parse_str(text).ok().filter(|id| !id.is_nil())
}

impl Nodes {
    pub(crate) fn obey(&self, command: Inbound) {
        // it can be the first of a new connection
        self.follow_link();
        match command {
            Inbound::CreateNodeInstanceResult(m) => self.registered(&m.machine_guid, &m.node_id),
            Inbound::SendNodeInstances => self.tell_all_states(),
            Inbound::StartAlarmStreaming(m) => self.ask_alerts(Request::Stream {
                node: m.node_id,
                version: m.version,
            }),
            Inbound::SendAlarmCheckpoint(m) => self.ask_alerts(Request::Check {
                node: m.node_id,
                claim: m.claim_id,
                version: m.version,
            }),
            Inbound::SendAlarmConfiguration(m) => self.ask_alerts(Request::Definition {
                hash: m.config_hash,
            }),
            Inbound::ContextsCheckpoint(m) => {
                if let Some(host) = self.addressed("checkpoint", &m.claim_id, &m.node_id) {
                    self.mark(|board, now| {
                        let node = board.node(host.machine_guid);
                        node.contexts_there = Some(m.version_hash);
                        node.arm(What::Check, now);
                    });
                }
            }
            Inbound::StopStreamingContexts(m) => {
                if let Some(host) = self.addressed("stop streaming", &m.claim_id, &m.node_id) {
                    self.board.lock().node(host.machine_guid).clear(What::Check);
                    if let Some(contexts) = self.contexts() {
                        contexts.stop(&host.machine_guid);
                    }
                }
            }
        }
    }

    fn ask_alerts(&self, request: Request) {
        match self.alerts() {
            Some(alerts) if self.board.lock().takes_data => alerts.ask(request),
            _ => tracing::debug!("ACLK: ignoring {request:?}, there are no alerts for Cloud"),
        }
    }

    /// The host that a message about contexts is for. Cloud can mean another claim of the same machine.
    fn addressed(&self, what: &str, claim_id: &str, node_id: &str) -> Option<Arc<Host>> {
        if !self.board.lock().takes_data {
            return None;
        }
        let own = *self.claim.lock();
        if own.is_none() || id(claim_id) != own {
            tracing::warn!(
                "RRDCONTEXT: received {what} command for claim id '{claim_id}', which is not ours. \
                 Ignoring it."
            );
            return None;
        }
        let host = self
            .hosts()
            .and_then(|hosts| hosts.by_node_id(&id(node_id)?));
        if host.is_none() {
            tracing::warn!(
                "RRDCONTEXT: received {what} command for node id '{node_id}', but there is no such \
                 node here. Ignoring it."
            );
        }
        host
    }

    /// Cloud gave a node its id. It may say so more than once.
    fn registered(&self, machine_guid: &str, node_id: &str) {
        let (Some(guid), Some(node_id)) = (id(machine_guid), id(node_id)) else {
            tracing::error!(
                "ACLK: Cloud gave node id '{node_id}' to '{machine_guid}', which cannot be read"
            );
            return;
        };
        let Some(host) = self.hosts().and_then(|hosts| hosts.by_guid(&guid)) else {
            tracing::error!("ACLK: Cloud gave a node id to '{machine_guid}', which is not here");
            return;
        };
        // held until the id is queued for the database: a removal in between would be undone by it
        let Some(host) = host.pin() else {
            tracing::info!(
                "ACLK: ignoring the node id of '{}', it is being removed",
                host.info().hostname
            );
            return;
        };
        let known = host.node_id.load_full().map(|id| *id);
        let claim = *self.claim.lock();
        let is_ours = {
            let mut board = self.board.lock();
            let was_claimed_again = board.was_claimed_again;
            let node = board.node(guid);
            !node.is_unregistered
                && (!was_claimed_again || known.is_some() || node.asked_under == claim)
        };
        if !is_ours {
            tracing::info!(
                "ACLK: ignoring the node id of '{}', it is from before a change here",
                host.info().hostname
            );
            return;
        }
        if known != Some(node_id) {
            self.set_node_id(&host, Some(node_id));
            self.daemon.store(Write::NodeId {
                host: guid,
                node_id: Some(node_id),
            });
        }
        if !host.is_localhost {
            self.daemon.tell_child(&host);
        }
        self.mark(|board, now| {
            let node = board.node(guid);
            node.times_asked = 0;
            node.is_told_to_wait = false;
            node.set(What::State, now + STATE_AFTER_ID);
            node.arm(What::Manifest, now + SETTLE);
        });
    }

    fn tell_all_states(&self) {
        let Some(hosts) = self.hosts() else {
            return;
        };
        let guids: Vec<_> = hosts.all().iter().map(|host| host.machine_guid).collect();
        self.mark(|board, now| {
            for guid in guids {
                let node = board.node(guid);
                node.state_is_asked = true;
                node.set(What::State, now);
                node.arm(What::Manifest, now + SETTLE);
            }
        });
    }
}
