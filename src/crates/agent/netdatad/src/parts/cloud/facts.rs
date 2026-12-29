// SPDX-License-Identifier: GPL-3.0-or-later
//! What `nd-cloud-nodes` asks of the rest of the daemon, and tells it.

use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use nd_cloud::Parent;
use nd_cloud_nodes::Daemon;
use nd_metadata::Write;
use nd_model::Host;
use nd_pulse::Counters;
use uuid::Uuid;

use crate::parts::metadata::Metadata;
use crate::parts::ml::Ml;
use crate::parts::streaming::Streaming;

/// It is made before streaming, which asks for the claim.
pub struct Facts {
    metadata: Arc<Metadata>,
    streaming: OnceLock<Weak<Streaming>>,
    counters: OnceLock<Arc<Counters>>,
}

impl Facts {
    pub fn new(metadata: Arc<Metadata>) -> Self {
        Self {
            metadata,
            streaming: OnceLock::new(),
            counters: OnceLock::new(),
        }
    }

    pub fn connect(&self, streaming: &Arc<Streaming>, counters: &Arc<Counters>) {
        // there is one of each
        let _ = self.streaming.set(Arc::downgrade(streaming));
        let _ = self.counters.set(counters.clone());
    }

    fn streaming(&self) -> Option<Arc<Streaming>> {
        self.streaming.get()?.upgrade()
    }
}

impl Daemon for Facts {
    fn ml_capable(&self) -> bool {
        true
    }
    fn ml_enabled(&self, host: &Host) -> bool {
        Ml::is_on(host)
    }
    fn child_has_functions(&self, host: &Host) -> bool {
        self.streaming()
            .is_some_and(|streaming| streaming.child_has_functions(host))
    }
    fn store(&self, write: Write) {
        self.metadata.submit_or_log(vec![write]);
    }
    fn tell_child(&self, host: &Arc<Host>) {
        if let Some(streaming) = self.streaming() {
            streaming.node_id_changed(host);
        }
    }
    fn child_claim_id(&self, host: &Host) -> Option<Uuid> {
        self.streaming()?.claim_of_child(host)
    }
    fn parent(&self) -> Parent {
        self.streaming()
            .map(|streaming| streaming.parent())
            .unwrap_or_default()
    }
    fn claiming_reloaded(&self) {
        if let Some(streaming) = self.streaming() {
            streaming.claim_changed();
        }
    }
    fn message_acked(&self, latency: Duration) {
        if let Some(counters) = self.counters.get() {
            counters.cloud_acknowledged(latency);
        }
    }
}
