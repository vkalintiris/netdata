// SPDX-License-Identifier: GPL-3.0-or-later
mod clean;
mod define;
mod report;

pub use clean::CleanupReport;
pub use define::{HostError, HostSpec, machine_guid};
pub use report::{Counts, TierLimits, TierReport};

use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, AtomicI64},
};

use indexmap::IndexMap;
use nd_base::Seconds;
use parking_lot::RwLock;
use rustc_hash::FxBuildHasher;
use uuid::Uuid;

use nd_base::STORAGE_TIERS;

use crate::{
    Hooks, Host,
    points::{Shared, StoredPoints},
};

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

/// All hosts of this daemon, itself first when it is defined first, then in the order they appeared.
pub struct Hosts {
    pub settings: Settings,
    pub hooks: Arc<dyn Hooks>,
    pub(crate) shared: Arc<Shared>,
    pub(crate) localhost: OnceLock<Arc<Host>>,
    pub(crate) index: RwLock<IndexMap<Uuid, Arc<Host>, FxBuildHasher>>,
    /// The daemon stops: no host starts to be collected.
    pub(crate) has_ended: AtomicBool,
}

impl Hosts {
    pub fn new(settings: Settings, hooks: Arc<dyn Hooks>) -> Arc<Self> {
        Arc::new(Self {
            shared: Arc::new(Shared {
                hooks: hooks.clone(),
                gap_when_lost: settings.gap_when_lost,
                backfill: settings.backfill,
                stored: StoredPoints::default(),
                clock_told: AtomicI64::new(0),
            }),
            settings,
            hooks,
            localhost: OnceLock::new(),
            index: RwLock::default(),
            has_ended: AtomicBool::new(false),
        })
    }
    /// How many points collection stored in each tier since the start, in all hosts. Not counted are the last points of
    /// higher tiers, stored when a dimension ends.
    pub fn stored_points(&self) -> [u64; STORAGE_TIERS] {
        self.shared.stored.total()
    }
    /// The host this daemon runs on. None until it is created at startup.
    pub fn localhost(&self) -> Option<Arc<Host>> {
        self.localhost.get().cloned()
    }
    /// A copy of the list, so that callers hold no lock while they work.
    pub fn all(&self) -> Vec<Arc<Host>> {
        self.index.read().values().cloned().collect()
    }
    pub fn by_guid(&self, guid: &Uuid) -> Option<Arc<Host>> {
        self.index.read().get(guid).cloned()
    }
    /// By host name; `localhost` is this daemon. The first one when several have the name.
    pub fn by_hostname(&self, hostname: &str) -> Option<Arc<Host>> {
        if hostname == "localhost" {
            return self.localhost();
        }
        let index = self.index.read();
        let found = index.values().find(|h| &*h.info().hostname == hostname);
        found.cloned()
    }
    /// By the identity that Netdata Cloud gave it.
    pub fn by_node_id(&self, node_id: &Uuid) -> Option<Arc<Host>> {
        let index = self.index.read();
        let found = index
            .values()
            .find(|host| host.node_id.load().as_deref() == Some(node_id));
        found.cloned()
    }
}
