// SPDX-License-Identifier: GPL-3.0-or-later
//! What `nd-streaming` asks of the rest of the daemon, and tells it.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, Weak};

use nd_base::{DbMode, Seconds};
use nd_functions::Functions;
use nd_metadata::Write;
use nd_model::{Host, HostTier};
use nd_stream_proto::Capabilities;
use nd_streaming::receive::{Daemon, Departure, Health, Receivers};
use nd_streaming::{Agent, Environment, Features, HostCalls, News};
use uuid::Uuid;

use super::{Needs, Streaming};
use crate::parts::cloud::CloudHandles;
use crate::parts::metadata::Metadata;
use crate::parts::ml::Ml;
use crate::parts::model::functions_of;
use crate::parts::storage;
use crate::status::now_s;

/// What both sides of streaming ask about.
pub struct ForStreaming {
    functions: Arc<Functions>,
    pub(super) health: Arc<nd_health::Health>,
    metadata: Arc<Metadata>,
    pub(super) cloud: CloudHandles,
    /// Queries of users that run now.
    queries: Arc<AtomicUsize>,
    pub(super) started: Seconds,
    /// The medians of the last starts and stops, in milliseconds.
    start_time_ms: u32,
    shutdown_time_ms: u32,
    /// The daemon is ready, and does not stop yet.
    pub(super) accepts: AtomicBool,
    /// They need the sender, and the sender this value.
    receivers: OnceLock<Weak<Receivers>>,
}

impl ForStreaming {
    pub(super) fn new(needs: Needs) -> Self {
        let (start_time_ms, shutdown_time_ms) = needs.metadata.restart_times();
        Self {
            functions: needs.functions,
            health: needs.health,
            metadata: needs.metadata,
            cloud: needs.cloud,
            queries: needs.queries,
            started: needs.started,
            start_time_ms,
            shutdown_time_ms,
            accepts: AtomicBool::new(false),
            receivers: OnceLock::new(),
        }
    }

    pub(super) fn connect(&self, receivers: &Arc<Receivers>) {
        // there is one
        let _ = self.receivers.set(Arc::downgrade(receivers));
    }

    /// `None` until [`super::receive`]. There is no host then, so nobody has a child yet.
    fn receivers(&self) -> Option<Arc<Receivers>> {
        self.receivers.get()?.upgrade()
    }

    /// The higher tiers of a child are being filled, which reads much.
    pub(super) fn is_backfilling(&self) -> bool {
        self.receivers().is_some_and(|r| r.is_backfilling())
    }

    fn child_can(&self, host: &Host, what: Capabilities) -> bool {
        let received = self.receivers().and_then(|r| r.status(host));
        received
            .and_then(|status| status.connection)
            .is_some_and(|child| child.capabilities.contains(what))
    }

    /// The child of the host sends its models and anomalies.
    fn has_models_of_child(&self, host: &Host) -> bool {
        self.child_can(host, Capabilities::ML_MODELS)
    }
}

/// For Cloud, and what shows it.
impl Streaming {
    /// See [`ForStreaming::has_models_of_child`].
    pub fn has_models_of_child(&self, host: &Host) -> bool {
        self.sending.for_streaming.has_models_of_child(host)
    }

    pub fn child_has_functions(&self, host: &Host) -> bool {
        self.sending
            .for_streaming
            .child_can(host, Capabilities::FUNCTIONS)
    }

    /// The claim id that the agent of a child has.
    pub fn claim_of_child(&self, host: &Host) -> Option<Uuid> {
        let host = self.hosts.by_guid(&host.machine_guid)?;
        let link = self.sender().link(&host);
        link.claim_of_origin().or_else(|| link.claim_of_parent())
    }

    /// `rrdhost_claim_id_get()`
    pub fn claim_of(&self, host: &Host) -> Option<Uuid> {
        if host.is_localhost {
            self.sending.for_streaming.cloud.line.effective_claim_id()
        } else {
            self.claim_of_child(host)
        }
    }

    /// What our parent told of Cloud.
    pub fn parent(&self) -> nd_cloud::Parent {
        let Some(local) = self.hosts.localhost() else {
            return nd_cloud::Parent::default();
        };
        let sender = self.sender();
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
        self.receivers.tell_child(host, News::NodeId);
        self.sending.path_changed(host);
    }

    /// Our parent learns the new claim id.
    pub fn claim_changed(&self) {
        for host in self.hosts.all() {
            if host.is_localhost || host.is_virtual() {
                self.sender().claim_changed(&host);
            }
        }
    }
}

impl Environment for ForStreaming {
    fn agent(&self) -> Agent {
        Agent {
            claim_id: self.cloud.line.claim_id(),
            is_cloud_online: self.cloud.line.online(),
            started: self.started,
            start_time_ms: self.start_time_ms,
            shutdown_time_ms: self.shutdown_time_ms,
        }
    }

    fn features(&self, host: &Host) -> Features {
        Features {
            health: self.health.is_host_on(host),
            ml: Ml::is_on(host) || self.has_models_of_child(host),
        }
    }

    fn calls(&self, host: &Host) -> Option<HostCalls> {
        Some(HostCalls {
            service: self.functions.clone(),
            host: functions_of(host)?,
        })
    }

    fn may_replicate(&self) -> bool {
        self.queries.load(Ordering::Relaxed) == 0 && !self.is_backfilling()
    }

    fn node_id_adopted(&self, host: &Arc<Host>, url: &str) {
        let node_id = host.node_id.load().as_deref().copied();
        self.metadata.submit_or_log(vec![Write::NodeId {
            host: host.machine_guid,
            node_id,
        }]);
        // the dashboard of this agent talks to the Cloud of the parent
        self.cloud.line.set_conf_value("url", url);
        // the catalogue has the node id too
        host.hooks().host_changed(host);
    }

    fn tell_child(&self, host: &Arc<Host>, news: News) {
        if let Some(receivers) = self.receivers() {
            receivers.tell_child(host, news);
        }
    }
}

/// What the side that receives asks and tells, besides [`ForStreaming`].
pub struct ForReceivers {
    pub for_streaming: Arc<ForStreaming>,
    pub storage: Arc<storage::Storage>,
    pub ml: Option<Arc<Ml>>,
}

/// Health counts from now on, while the receiver says a time.
fn child(health: Health, now: Seconds) -> nd_health::Child {
    nd_health::Child {
        is_on: health.enabled,
        delay: health.postponed_until.saturating_sub(now).max(0),
        log_retention: health.log_retention_s,
    }
}

impl Daemon for ForReceivers {
    fn tiers(&self, mode: DbMode, history: u32, update_every: u32) -> Box<[HostTier]> {
        self.storage.tiers_of_child(mode, history, update_every)
    }

    fn accepts_children(&self) -> bool {
        self.for_streaming.accepts.load(Ordering::Relaxed)
    }

    fn cloud_url(&self) -> String {
        self.for_streaming.cloud.line.url()
    }

    fn connected(&self, host: &Arc<Host>, health: Health) {
        // its stored charts are read here, once, and not by the first chart that it defines on a thread of all children
        if let Some(contexts) = nd_contexts::model::host(host) {
            drop(contexts.open());
        }
        let for_streaming = &self.for_streaming;
        for_streaming
            .health
            .child_connected(host, &child(health, now_s()));
        if let Some(ml) = &self.ml {
            ml.start_host(host);
        }
        for_streaming.cloud.nodes.child_connected(host);
    }

    fn disconnected(&self, host: &Arc<Host>, departure: Departure) {
        let for_streaming = &self.for_streaming;
        let delay = departure.tell_cloud_after;
        for_streaming.cloud.nodes.child_disconnected(host, delay);
        if let Some(functions) = functions_of(host) {
            functions.retire_all();
        }
        if let Some(ml) = &self.ml {
            ml.stop_host(host);
        }
        if let Some(contexts) = nd_contexts::model::host(host) {
            contexts.disconnected();
        }
        for_streaming
            .health
            .child_disconnected(host, departure.stop_health);
    }

    fn claimed(&self, host: &Arc<Host>, claim_id: Option<Uuid>) {
        self.for_streaming
            .metadata
            .submit_or_log(vec![Write::ClaimId {
                host: host.machine_guid,
                claim_id,
            }]);
    }

    fn ml_model(&self, host: &Arc<Host>, json: &[u8]) {
        if let Some(ml) = &self.ml {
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
