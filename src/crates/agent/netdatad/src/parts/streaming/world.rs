// SPDX-License-Identifier: GPL-3.0-or-later
//! What `nd-streaming` asks of the rest of the daemon, and tells it.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use nd_base::{DbMode, Seconds};
use nd_metadata::Write;
use nd_model::{Host, HostTier};
use nd_stream_proto::Capabilities;
use nd_streaming::receive::{Daemon, Departure, Health};
use nd_streaming::{Agent, Environment, Features, HostCalls, News};
use uuid::Uuid;

use super::Streaming;
use crate::parts::ml::Ml;
use crate::parts::model::functions_of;
use crate::status::now_s;

impl Streaming {
    fn child_can(&self, host: &Host, what: Capabilities) -> bool {
        let received = self.receivers().and_then(|r| r.status(host));
        received
            .and_then(|status| status.connection)
            .is_some_and(|child| child.capabilities.contains(what))
    }

    /// The child of the host sends its models and anomalies.
    pub fn has_models_of_child(&self, host: &Host) -> bool {
        self.child_can(host, Capabilities::ML_MODELS)
    }
}

/// For Cloud, and what shows it.
impl Streaming {
    pub fn child_has_functions(&self, host: &Host) -> bool {
        self.child_can(host, Capabilities::FUNCTIONS)
    }

    /// The claim id that the agent of a child has.
    pub fn claim_of_child(&self, host: &Host) -> Option<Uuid> {
        let host = self.hosts.get()?.by_guid(&host.machine_guid)?;
        let link = self.sender()?.link(&host);
        link.claim_of_origin().or_else(|| link.claim_of_parent())
    }

    /// `rrdhost_claim_id_get()`
    pub fn claim_of(&self, host: &Host) -> Option<Uuid> {
        if host.is_localhost {
            self.needs.cloud.line.effective_claim_id()
        } else {
            self.claim_of_child(host)
        }
    }

    /// What our parent told of Cloud.
    pub fn parent(&self) -> nd_cloud::Parent {
        let local = self.hosts.get().and_then(|hosts| hosts.localhost());
        let Some((sender, local)) = self.sender().zip(local) else {
            return nd_cloud::Parent::default();
        };
        let has_ids = sender.status(&local).is_some_and(|status| {
            status.state.is_connected() && status.capabilities.contains(Capabilities::NODE_ID)
        });
        nd_cloud::Parent {
            claim_id: sender.link(&local).claim_of_parent(),
            indirect: has_ids && local.node_id.load().is_some(),
        }
    }

    /// Cloud gave the host its node id, or this agent has another claim.
    pub fn node_id_changed(&self, host: &Arc<Host>) {
        if let Some(receivers) = self.receivers() {
            receivers.tell_child(host, News::NodeId);
        }
        self.path_changed(host);
    }

    /// Our parent learns the new claim id.
    pub fn claim_changed(&self) {
        let (Some(sender), Some(hosts)) = (self.sender(), self.hosts.get()) else {
            return;
        };
        for host in hosts.all() {
            if host.is_localhost || host.is_virtual() {
                sender.claim_changed(&host);
            }
        }
    }
}

impl Environment for Streaming {
    fn agent(&self) -> Agent {
        Agent {
            claim_id: self.needs.cloud.line.claim_id(),
            is_cloud_online: self.needs.cloud.line.online(),
            started: self.needs.started,
            start_time_ms: self.start_time_ms,
            shutdown_time_ms: self.shutdown_time_ms,
        }
    }

    fn features(&self, host: &Host) -> Features {
        Features {
            health: self.needs.health.is_host_on(host),
            ml: Ml::is_on(host) || self.has_models_of_child(host),
        }
    }

    fn calls(&self, host: &Host) -> Option<HostCalls> {
        Some(HostCalls {
            service: self.needs.functions.clone(),
            host: functions_of(host)?,
        })
    }

    fn may_replicate(&self) -> bool {
        self.needs.queries.load(Ordering::Relaxed) == 0
            && self.receivers().is_none_or(|r| !r.is_backfilling())
    }

    fn node_id_adopted(&self, host: &Arc<Host>, url: &str) {
        let node_id = host.node_id.load().as_deref().copied();
        self.needs.metadata.submit_or_log(vec![Write::NodeId {
            host: host.machine_guid,
            node_id,
        }]);
        // the dashboard of this agent talks to the Cloud of the parent
        self.needs.cloud.line.set_conf_value("url", url);
        // the catalogue has the node id too
        if let Some(hosts) = self.hosts.get() {
            hosts.hooks.host_changed(host);
        }
    }

    fn tell_child(&self, host: &Arc<Host>, news: News) {
        if let Some(receivers) = self.receivers() {
            receivers.tell_child(host, news);
        }
    }
}

/// Health counts from now on, while the receiver says a time.
fn child(health: Health, now: Seconds) -> nd_health::Child {
    nd_health::Child {
        is_on: health.enabled,
        delay: health.postponed_until.saturating_sub(now).max(0),
        log_retention: health.log_retention_s,
    }
}

impl Daemon for Streaming {
    fn tiers(&self, mode: DbMode, history: u32, update_every: u32) -> Box<[HostTier]> {
        let storage = &self.needs.storage;
        storage.tiers_of_child(mode, history, update_every)
    }

    fn accepts_children(&self) -> bool {
        self.accepts.load(Ordering::Relaxed)
    }

    fn cloud_url(&self) -> String {
        self.needs.cloud.line.url()
    }

    fn connected(&self, host: &Arc<Host>, health: Health) {
        // its stored charts are read here, once, and not by the first chart that it defines on a thread of all children
        if let Some(contexts) = nd_contexts::model::host(host) {
            drop(contexts.open());
        }
        let needs = &self.needs;
        needs.health.child_connected(host, &child(health, now_s()));
        if let Some(ml) = &needs.ml {
            ml.start_host(host);
        }
        needs.cloud.nodes.child_connected(host);
    }

    fn disconnected(&self, host: &Arc<Host>, departure: Departure) {
        let needs = &self.needs;
        let delay = departure.tell_cloud_after;
        needs.cloud.nodes.child_disconnected(host, delay);
        if let Some(functions) = functions_of(host) {
            functions.retire_all();
        }
        if let Some(ml) = &needs.ml {
            ml.stop_host(host);
        }
        if let Some(contexts) = nd_contexts::model::host(host) {
            contexts.disconnected();
        }
        needs.health.child_disconnected(host, departure.stop_health);
    }

    fn claimed(&self, host: &Arc<Host>, claim_id: Option<Uuid>) {
        self.needs.metadata.submit_or_log(vec![Write::ClaimId {
            host: host.machine_guid,
            claim_id,
        }]);
    }

    fn ml_model(&self, host: &Arc<Host>, json: &[u8]) {
        if let Some(ml) = &self.needs.ml {
            ml.model_received(host, json);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_delay_is_what_is_left_of_it() {
        let health = |postponed_until| Health {
            enabled: true,
            postponed_until,
            log_retention_s: 86400,
        };
        assert_eq!(child(health(160), 100).delay, 60);
        assert_eq!(child(health(0), 100).delay, 0);
    }
}
