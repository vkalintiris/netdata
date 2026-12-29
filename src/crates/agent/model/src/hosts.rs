// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::Arc;

use indexmap::IndexMap;
use nd_base::Seconds;
use parking_lot::RwLock;
use rustc_hash::FxBuildHasher;
use uuid::Uuid;

use crate::{Hooks, Host};

/// What higher tiers get from lower ones when a dimension starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backfill {
    /// Only what is newer than their own samples, and nothing when they have none.
    New,
    Full,
    None,
}

/// The options of the `[db]` section that the model needs.
#[derive(Clone, Debug)]
pub struct Settings {
    /// Points without a sample are stored as gaps from this many on. It is the option plus 2.
    pub gap_when_lost: u32,
    pub backfill: Backfill,
    pub cleanup_obsolete_charts_after: Seconds,
    pub cleanup_orphan_hosts_after: Seconds,
    /// Zero keeps them for ever.
    pub cleanup_ephemeral_hosts_after: Seconds,
}

/// All hosts of this daemon, itself first, then in the order they appeared.
pub struct Hosts {
    pub settings: Settings,
    pub hooks: Arc<dyn Hooks>,
    pub(crate) index: RwLock<IndexMap<Uuid, Arc<Host>, FxBuildHasher>>,
}

impl Hosts {
    pub fn new(settings: Settings, hooks: Arc<dyn Hooks>) -> Arc<Self> {
        Arc::new(Self {
            settings,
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
