// SPDX-License-Identifier: GPL-3.0-or-later
//! The contexts of the nodes. `nd-contexts` compares and collects what changed; here are the messages, and who may have
//! them when.

use nd_cloud::proto::{ContextUpdated, ContextsSnapshot, ContextsUpdated};
use nd_cloud::{Outbound, SendError};
use nd_contexts::{Catalogue, ContextRecord, Identity};
use nd_model::{Chart, Host};
use uuid::Uuid;

use crate::board::{SOON, What};
use crate::{Nodes, wall_clock};

/// What this crate asks of the contexts. Hosts are given by machine GUID.
pub trait Contexts: Send + Sync + 'static {
    /// Cloud wants the changes, and has contexts with this hash. None when it needs all of them, whatever it has.
    fn check(&self, host: &Uuid, version_hash: Option<u64>);
    /// Cloud does not want the changes any more.
    fn stop(&self, host: &Uuid);
    /// The host has another node id, or none any more: queries can name it by that.
    fn renamed(&self, host: &Host);
}

impl Contexts for Catalogue<Chart> {
    fn check(&self, host: &Uuid, version_hash: Option<u64>) {
        if let Some(host) = self.host(host) {
            // any other hash than its own makes it send everything
            host.checkpoint(version_hash.unwrap_or_else(|| !host.version_hash()));
        }
    }
    fn stop(&self, host: &Uuid) {
        if let Some(host) = self.host(host) {
            host.stop_streaming();
        }
    }
    fn renamed(&self, host: &Host) {
        if let Some(contexts) = self.host(&host.machine_guid) {
            contexts.set_identity(Identity {
                hostname: host.info().hostname.clone(),
                node_id: host.node_id.load_full().map(|id| *id),
            });
        }
    }
}

fn message(record: &ContextRecord) -> ContextUpdated<'_> {
    let time = |at| u64::try_from(at).unwrap_or_default();
    ContextUpdated {
        id: record.id.as_bytes(),
        version: record.version,
        first_entry: time(record.first),
        last_entry: time(record.last),
        deleted: record.deleted,
        title: record.title.as_bytes(),
        priority: record.priority.into(),
        chart_type: record.chart_type.name().as_bytes(),
        units: record.units.as_bytes(),
        family: record.family.as_bytes(),
    }
}

/// For the [`nd_contexts::Backend`] of the daemon, and what gives the catalogue its ticks.
impl Nodes {
    /// What to give to `Catalogue::tick`.
    pub fn contexts_state(&self) -> nd_contexts::Cloud {
        match self.line() {
            Some(line) if line.takes_data() => nd_contexts::Cloud::Online,
            _ if self.claim.lock().is_some() => nd_contexts::Cloud::Offline,
            _ => nd_contexts::Cloud::Unclaimed,
        }
    }

    /// For `Backend::send_snapshot`.
    pub fn send_contexts(&self, host: &Uuid, contexts: &[ContextRecord], version_hash: u64) {
        self.send_about_contexts(host, |claim_id, node_id| {
            let mut snapshot = ContextsSnapshot::new(claim_id, node_id, version_hash);
            for context in contexts {
                snapshot.add(&message(context));
            }
            Outbound::ContextsSnapshot(snapshot)
        });
    }

    /// For `Backend::send_updates`.
    pub fn send_context_updates(&self, host: &Uuid, updates: &[ContextRecord], version_hash: u64) {
        let now = wall_clock().as_micros() as u64;
        self.send_about_contexts(host, |claim_id, node_id| {
            let mut updated = ContextsUpdated::new(claim_id, node_id, version_hash, now);
            for context in updates {
                updated.add(&message(context));
            }
            Outbound::ContextsUpdated(updated)
        });
    }

    fn send_about_contexts(
        &self,
        guid: &Uuid,
        make: impl FnOnce(&[u8], &[u8]) -> Outbound<'static>,
    ) {
        let host = self.hosts().and_then(|hosts| hosts.by_guid(guid));
        let node_id = host.and_then(|host| host.node_id.load_full());
        let (Some(node_id), Some(claim_id)) = (node_id, *self.claim.lock()) else {
            return;
        };
        let message = make(
            claim_id.to_string().as_bytes(),
            node_id.to_string().as_bytes(),
        );
        match self.send(message) {
            Ok(()) | Err(SendError::Offline) => {}
            // Without this message Cloud would be wrong until it checks again, so it gets everything later.
            Err(SendError::Busy) => self.mark(|board, now| {
                let node = board.node(*guid);
                node.contexts_there = None;
                node.arm(What::Check, now + SOON);
            }),
            Err(e @ (SendError::NoTopic | SendError::TooBig)) => {
                tracing::error!("ACLK: cannot send the contexts of node '{node_id}': {e}");
            }
        }
    }

    /// The answer comes later, by [`Self::send_contexts`]. While Cloud has not read what it got, nobody else is asked.
    pub(crate) fn check_contexts(&self, host: &Host) -> Result<(), SendError> {
        if self.line().is_none_or(|line| line.is_backed_up()) {
            return Err(SendError::Busy);
        }
        let there = self.board.lock().node(host.machine_guid).contexts_there;
        if let Some(contexts) = self.contexts() {
            contexts.check(&host.machine_guid, there);
        }
        Ok(())
    }
}
