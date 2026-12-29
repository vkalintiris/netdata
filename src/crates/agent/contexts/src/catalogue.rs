// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::{
    Arc,
    atomic::{
        AtomicBool, AtomicI64,
        Ordering::{AcqRel, Relaxed},
    },
};

use nd_base::Seconds;
use nd_model::Text;
use parking_lot::Mutex;
use rustc_hash::FxHashSet;
use uuid::Uuid;

use crate::{
    Backend, Cloud, Host, Identity, LiveChart, Window,
    host::{Recheck, Shared},
    list::List,
};

/// After an engine dropped samples, the retention of many metrics is read. More drops tend to follow, so it waits for them.
const RECHECK_AFTER: Seconds = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub cardinality_limit: Option<CardinalityLimit>,
    /// How long the instances of a host without charts stay in memory after they were last used.
    pub unload_after: Seconds,
}

/// `[db] extreme cardinality protection`: contexts whose instances come and go keep only so many of those that have no data
/// in tier 0 any more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CardinalityLimit {
    /// `extreme cardinality keep instances`, from 1.
    pub keep_instances: u32,
    /// `extreme cardinality min ephemerality`: the percentage of such instances from which the limit applies.
    pub min_ephemerality: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            cardinality_limit: Some(CardinalityLimit {
                keep_instances: 1000,
                min_ephemerality: 50,
            }),
            unload_after: 600,
        }
    }
}

/// The contexts of all hosts, collected or archived.
///
/// Two things must be called regularly: [`tick`](Self::tick) each second, and [`work`](Self::work) from background threads.
pub struct Catalogue<L: LiveChart> {
    shared: Arc<Shared>,
    hosts: List<Host<L>>,
    /// What to look at again, and since when that is known.
    recheck: Mutex<Option<(Seconds, Recheck)>>,
}

impl<L: LiveChart> Catalogue<L> {
    pub fn new(settings: Settings, backend: Box<dyn Backend>, now: Seconds) -> Self {
        Self {
            shared: Arc::new(Shared {
                backend,
                settings,
                now: AtomicI64::new(now),
                rotated: AtomicBool::new(false),
            }),
            hosts: List::default(),
            recheck: Mutex::default(),
        }
    }
    pub(crate) fn now(&self) -> Seconds {
        self.shared.now.load(Relaxed)
    }

    /// Adds a host, or finds the one that is known. It returns at once; [`work`](Self::work) looks at what the host has.
    /// `is_stored` tells that its charts are in the database and its samples outlive the daemon.
    pub fn add_host(&self, guid: Uuid, identity: Identity, is_stored: bool) -> Arc<Host<L>> {
        let id = Text::new(&guid.to_string());
        let (host, is_new) = self.hosts.get_or_insert(&id, || {
            Host::new(guid, identity.clone(), is_stored, self.shared.clone())
        });
        if !is_new && **host.identity() != identity {
            host.set_identity(identity);
        }
        host
    }
    pub fn host(&self, guid: &Uuid) -> Option<Arc<Host<L>>> {
        self.hosts.get(&guid.to_string())
    }
    /// In the order they were added.
    pub fn hosts(&self) -> impl Iterator<Item = Arc<Host<L>>> + use<L> {
        let hosts = self.hosts.snapshot();
        (0..hosts.len()).filter_map(move |at| hosts.get(at).cloned())
    }
    /// The host was deleted, with its rows and samples.
    pub fn remove_host(&self, guid: &Uuid) {
        self.hosts.remove_if(|host| host.guid == *guid);
    }

    /// How many different contexts the hosts have.
    pub fn unique_contexts(&self) -> usize {
        let mut ids: FxHashSet<Text> = FxHashSet::default();
        for host in self.hosts() {
            ids.extend(host.contexts().map(|context| context.id.clone()));
        }
        ids.len()
    }

    /// Adds up what changed, stores it and tells Cloud. Once per second, from one thread.
    pub fn tick(&self, now: Seconds, cloud: Cloud) {
        self.shared.now.store(now, Relaxed);
        for host in self.hosts() {
            host.settle();
            host.publish(now, cloud);
            host.unload_if_idle();
        }
        let due = {
            let mut recheck = self.recheck.lock();
            // The clock may have been set back.
            recheck.take_if(|(since, _)| !(*since..*since + RECHECK_AFTER).contains(&now))
        };
        if let Some((_, what)) = due {
            for host in self.hosts().filter(|host| host.is_surveyed()) {
                let mut recheck = host.recheck.lock();
                *recheck = Some(recheck.map_or(what, |before| before.and(what)));
            }
        }
    }

    /// An engine dropped its oldest samples, of this window if it is known. Metrics may have less now, or nothing.
    pub fn rotated(&self, window: Option<Window>) {
        self.shared.rotated.store(true, Relaxed);
        let what = Recheck::new(window);
        let mut recheck = self.recheck.lock();
        *recheck = Some(match *recheck {
            Some((since, before)) => (since, before.and(what)),
            None => (self.now(), what),
        });
    }

    /// Does one piece of slow work, and returns false when there is none. Several threads may call it: right after the start
    /// there is one piece for each stored host.
    pub fn work(&self) -> bool {
        for host in self.hosts() {
            if !host.is_surveyed() && !host.survey_claimed.swap(true, AcqRel) {
                drop(host.open_in_passing());
                host.unload_if_idle();
                return true;
            }
        }
        for host in self.hosts() {
            let what = host.recheck.lock().take();
            if let Some(what) = what {
                host.recheck(what);
                return true;
            }
        }
        false
    }
}
