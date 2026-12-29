//! Messages about contexts: `context.cc`.

use prost::Message;

use crate::pb::context::v1 as pb;

/// `struct context_updated`. Times are in seconds.
#[derive(Clone, Copy, Debug, Default)]
pub struct ContextUpdated<'a> {
    pub id: &'a [u8],
    pub version: u64,
    pub first_entry: u64,
    pub last_entry: u64,
    pub deleted: bool,
    pub title: &'a [u8],
    pub priority: u64,
    pub chart_type: &'a [u8],
    pub units: &'a [u8],
    pub family: &'a [u8],
}

impl ContextUpdated<'_> {
    fn message(&self) -> pb::ContextUpdated {
        pb::ContextUpdated {
            id: self.id.into(),
            version: self.version,
            first_entry: self.first_entry,
            last_entry: self.last_entry,
            deleted: self.deleted,
            title: self.title.into(),
            priority: self.priority,
            chart_type: self.chart_type.into(),
            units: self.units.into(),
            family: self.family.into(),
        }
    }
}

/// `ContextsSnapshot`: all contexts of a node.
#[derive(Clone, Debug)]
pub struct ContextsSnapshot(pb::ContextsSnapshot);

impl ContextsSnapshot {
    /// `contexts_snapshot_new`.
    pub fn new(claim_id: &[u8], node_id: &[u8], version: u64) -> Self {
        Self(pb::ContextsSnapshot {
            claim_id: claim_id.into(),
            node_id: node_id.into(),
            version,
            ..Default::default()
        })
    }

    pub fn set_version(&mut self, version: u64) {
        self.0.version = version;
    }

    /// `contexts_snapshot_add_ctx_update`.
    pub fn add(&mut self, context: &ContextUpdated) {
        self.0.contexts.push(context.message());
    }

    /// `contexts_snapshot_2bin`.
    pub fn encode(self) -> Vec<u8> {
        self.0.encode_to_vec()
    }
}

/// `ContextsUpdated`: the contexts of a node that changed.
#[derive(Clone, Debug)]
pub struct ContextsUpdated(pb::ContextsUpdated);

impl ContextsUpdated {
    /// `contexts_updated_new`.
    pub fn new(claim_id: &[u8], node_id: &[u8], version_hash: u64, created_at: u64) -> Self {
        Self(pb::ContextsUpdated {
            claim_id: claim_id.into(),
            node_id: node_id.into(),
            version_hash,
            created_at,
            ..Default::default()
        })
    }

    /// `contexts_updated_update_version_hash`.
    pub fn set_version_hash(&mut self, version_hash: u64) {
        self.0.version_hash = version_hash;
    }

    /// `contexts_updated_add_ctx_update`.
    pub fn add(&mut self, context: &ContextUpdated) {
        self.0.context_updates.push(context.message());
    }

    /// `contexts_updated_2bin`.
    pub fn encode(self) -> Vec<u8> {
        self.0.encode_to_vec()
    }
}
