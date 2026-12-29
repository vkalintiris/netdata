// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::Arc;

use indexmap::IndexMap;
use nd_storage::Tier;
use parking_lot::RwLock;
use rustc_hash::FxBuildHasher;
use uuid::Uuid;

use crate::{Hooks, Host};

/// All hosts of this daemon, itself first, then in the order they appeared.
pub struct Hosts {
    /// The storage tiers, highest resolution first.
    pub tiers: Vec<Arc<dyn Tier>>,
    pub hooks: Arc<dyn Hooks>,
    pub(crate) index: RwLock<IndexMap<Uuid, Arc<Host>, FxBuildHasher>>,
}

impl Hosts {
    pub fn new(tiers: Vec<Arc<dyn Tier>>, hooks: Arc<dyn Hooks>) -> Arc<Self> {
        Arc::new(Self {
            tiers,
            hooks,
            index: RwLock::default(),
        })
    }
    /// The host this daemon runs on. None until it is created at startup.
    pub fn localhost(&self) -> Option<Arc<Host>> {
        self.index.read().first().map(|(_, host)| host.clone())
    }
    /// A copy of the list, so that callers hold no lock while they work.
    pub fn all(&self) -> Vec<Arc<Host>> {
        self.index.read().values().cloned().collect()
    }
    pub fn by_guid(&self, guid: &Uuid) -> Option<Arc<Host>> {
        self.index.read().get(guid).cloned()
    }
}
