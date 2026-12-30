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
/// Engines that keep samples only in memory never tell: with every sample they may drop one, and all of them when the last
/// user of a metric goes. So their metrics are looked at this often.
const RECHECK_AFTER: Seconds = 120;
/// More than this between two ticks is a clock that was set, or a machine that slept.
const CLOCK_STEP: Seconds = 60;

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
    /// When the hosts that are only in memory were last looked at.
    memory_checked: AtomicI64,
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
            memory_checked: AtomicI64::new(now),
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
        self.hosts.snapshot().into_filtered(|_| true)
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
        let before = self.shared.now.swap(now, Relaxed);
        // The engines show what is stored up to the clock, so another clock can show more, or less.
        if (now - before).abs() > CLOCK_STEP {
            for host in self.hosts().filter(|host| host.is_surveyed()) {
                host.request_check(Recheck::All);
            }
        }
        for host in self.hosts() {
            host.settle();
            host.publish(now, cloud);
            host.unload_if_idle();
            host.forget_identities(now);
            host.look_again(now);
        }
        let due = {
            let mut recheck = self.recheck.lock();
            // The clock may have been set back.
            recheck.take_if(|(since, _)| !(*since..*since + RECHECK_AFTER).contains(&now))
        };
        if let Some((_, what)) = due {
            for host in self.hosts().filter(|host| host.is_surveyed()) {
                host.request_check(what);
            }
        }
        let since = self.memory_checked.load(Relaxed);
        if !(since..since + RECHECK_AFTER).contains(&now) {
            self.memory_checked.store(now, Relaxed);
            for host in self.hosts().filter(|host| !host.is_stored) {
                host.request_check(Recheck::All);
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
        self.hosts().any(|host| host.check_requested())
    }
}
