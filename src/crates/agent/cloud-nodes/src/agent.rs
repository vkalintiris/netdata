// SPDX-License-Identifier: GPL-3.0-or-later
//! The daemon as the connection sees it: what it can do, who its nodes are, and to whom it belongs.

use std::time::Duration;

use nd_cloud::{Agent, AgentCapabilities, NodeCapabilities, NodeReport, Parent};
use nd_metadata::Write;
use nd_model::Host;
use uuid::Uuid;

use crate::board::What;
use crate::{Nodes, describe};

/// `metric_correlations_version`.
const METRIC_CORRELATIONS: u32 = 1;

impl Nodes {
    fn has_alerts(&self, host: &Host) -> bool {
        self.alerts().is_some_and(|alerts| alerts.is_on(host))
    }

    fn is_child_connected(host: &Host) -> bool {
        !host.is_localhost && !host.is_virtual() && host.is_online()
    }

    pub(crate) fn capabilities_of(&self, host: &Host) -> NodeCapabilities {
        let calls_child =
            || Self::is_child_connected(host) && self.daemon.child_has_functions(host);
        let has_dyncfg = || describe::functions_of(host).is_some_and(|f| f.available("config"));
        NodeCapabilities {
            ml_enabled: self.daemon.ml_enabled(host),
            health_enabled: self.has_alerts(host),
            functions: host.is_localhost || calls_child(),
            dyncfg: host.is_localhost || has_dyncfg(),
        }
    }

    fn report(&self, host: &Host) -> NodeReport {
        let status = self.status(host);
        NodeReport {
            hostname: host.info().hostname.to_string(),
            machine_guid: host.machine_guid_text.to_string(),
            claim_id: self.daemon.child_claim_id(host),
            node_id: host.node_id.load_full().map(|id| *id),
            hops: status.hops.into(),
            local: host.is_localhost,
            receiver_connected: Self::is_child_connected(host),
            alerts: self.alerts().map(|alerts| alerts.shown(host)),
        }
    }
}

impl Agent for Nodes {
    fn capabilities(&self) -> AgentCapabilities {
        let local = self.hosts().and_then(|hosts| hosts.localhost());
        let of_local = local.as_deref().map(|host| self.capabilities_of(host));
        let of_local = of_local.unwrap_or_default();
        AgentCapabilities {
            ml_capable: self.daemon.ml_capable(),
            ml_enabled: of_local.ml_enabled,
            metric_correlations_version: METRIC_CORRELATIONS,
            health_enabled: of_local.health_enabled,
        }
    }

    fn local_node_id(&self) -> Option<Uuid> {
        let local = self.hosts()?.localhost()?;
        local.node_id.load_full().map(|id| *id)
    }

    fn parent(&self) -> Parent {
        self.daemon.parent()
    }

    fn nodes(&self) -> Vec<NodeReport> {
        let hosts = self.hosts().map(|hosts| hosts.all()).unwrap_or_default();
        // archived hosts without an id were never in Cloud, but the user wants to see that
        hosts.iter().map(|host| self.report(host)).collect()
    }

    /// The node ids belong to the claim: with another one all nodes are introduced again.
    fn claim_id_changed(&self, claim_id: Option<Uuid>) {
        let hosts = self.hosts();
        let Some(local) = hosts.as_ref().and_then(|hosts| hosts.localhost()) else {
            tracing::error!("CLAIM: the claim was loaded before there are hosts");
            return;
        };
        self.label_proxy(&local);
        {
            let mut known = self.claim.lock();
            if *known == claim_id {
                return;
            }
            *known = claim_id;
        }
        let host = local.machine_guid;
        self.daemon
            .store(Write::InvalidateNodeIds { host, claim_id });
        self.daemon.store(Write::ClaimId { host, claim_id });

        let all = hosts.map(|hosts| hosts.all()).unwrap_or_default();
        for host in &all {
            self.set_node_id(host, None);
        }
        self.mark(|board, now| {
            board.was_claimed_again = true;
            board.farewells.clear();
            for node in board.nodes() {
                node.asked_under = None;
                node.times_asked = 0;
                node.labels_sent = None;
                node.manifest_sent = None;
                node.is_unregistered = false;
                node.clear(What::Check);
            }
            for host in all.iter().filter(|host| host.is_online()) {
                // it waits until the node has its new id
                board.node(host.machine_guid).arm(What::Info, now);
            }
        });
        for host in all.iter().filter(|host| Self::is_child_connected(host)) {
            self.daemon.tell_child(host);
        }
    }

    fn claiming_reloaded(&self) {
        self.daemon.claiming_reloaded();
    }

    fn message_acked(&self, latency: Duration) {
        self.daemon.message_acked(latency);
    }
}
