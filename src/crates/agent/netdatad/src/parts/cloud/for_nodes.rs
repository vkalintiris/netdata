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

/// The daemon as `nd-cloud-nodes` sees it. It is made before streaming, which asks for the claim.
pub struct ForNodes {
    metadata: Arc<Metadata>,
    streaming: OnceLock<Weak<Streaming>>,
    counters: Arc<Counters>,
}

impl ForNodes {
    pub fn new(metadata: Arc<Metadata>, counters: Arc<Counters>) -> Self {
        Self {
            metadata,
            streaming: OnceLock::new(),
            counters,
        }
    }

    pub fn connect(&self, streaming: &Arc<Streaming>) {
        // there is one
        let _ = self.streaming.set(Arc::downgrade(streaming));
    }

    fn streaming(&self) -> Option<Arc<Streaming>> {
        self.streaming.get()?.upgrade()
    }
}

impl Daemon for ForNodes {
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
        self.counters.cloud_acknowledged(latency);
    }
}
