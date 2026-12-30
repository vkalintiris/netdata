// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::{
    Weak,
    atomic::{
        AtomicU8,
        Ordering::{AcqRel, Relaxed},
    },
};

use nd_base::Algorithm;
use nd_model::Text;
use nd_storage::Retention;
use uuid::Uuid;

use crate::{
    Backend, DimensionDescription, Instance, LiveChart, Span, list::Named, span::AtomicRetention,
};

/// A dimension of a live chart owns it.
const LIVE: u8 = 1;
/// It got a sample since it became live, or since its host connected.
const COLLECTED: u8 = 1 << 1;
/// Its retention must be read again.
const CHECK: u8 = 1 << 2;
const HIDDEN: u8 = 1 << 3;
/// Only higher tiers have data of it.
const NOT_IN_TIER0: u8 = 1 << 4;

/// A dimension that has data, collected or not. What describes it never changes: a dimension that is described
/// differently gets a new object in the same place.
pub struct Metric<L: LiveChart> {
    pub uuid: Uuid,
    pub id: Text,
    pub name: Text,
    instance: Weak<Instance<L>>,
    retention: AtomicRetention,
    pub algorithm: Algorithm,
    state: AtomicU8,
}

impl<L: LiveChart> Named for Metric<L> {
    fn id(&self) -> &Text {
        &self.id
    }
}

impl<L: LiveChart> Metric<L> {
    pub(crate) fn live(
        description: DimensionDescription,
        instance: Weak<Instance<L>>,
        before: Option<&Self>,
        continues: bool,
    ) -> Self {
        // Samples stay under their id. A metric that got another one starts without any.
        let same = before.filter(|before| before.uuid == description.uuid);
        let mut state = LIVE | CHECK;
        if description.hidden {
            state |= HIDDEN;
        }
        if continues && !description.obsolete {
            state |= before.map_or(0, |before| before.state.load(Relaxed) & COLLECTED);
        }
        Self {
            uuid: description.uuid,
            id: description.id,
            name: description.name,
            instance,
            retention: AtomicRetention::new(same.and_then(Self::retention)),
            algorithm: description.algorithm,
            state: AtomicU8::new(state),
        }
    }

    pub(crate) fn archived(
        description: DimensionDescription,
        instance: Weak<Instance<L>>,
        stored: crate::Stored,
    ) -> Self {
        let mut state = if description.hidden { HIDDEN } else { 0 };
        if !stored.in_tier0 {
            state |= NOT_IN_TIER0;
        }
        Self {
            uuid: description.uuid,
            id: description.id,
            name: description.name,
            instance,
            retention: AtomicRetention::new(Some(stored.retention)),
            algorithm: description.algorithm,
            state: AtomicU8::new(state),
        }
    }

    /// The same archived metric in another instance.
    pub(crate) fn moved_to(&self, instance: Weak<Instance<L>>) -> Self {
        Self {
            uuid: self.uuid,
            id: self.id.clone(),
            name: self.name.clone(),
            instance,
            retention: AtomicRetention::new(self.retention()),
            algorithm: self.algorithm,
            state: AtomicU8::new(self.state.load(Relaxed) & (HIDDEN | NOT_IN_TIER0) | CHECK),
        }
    }

    /// It got a point, a gap too. [`Instance::sampled`] calls this only while a metric of the chart waits for one.
    #[inline]
    pub fn sampled(&self) {
        if self.state.load(Relaxed) & COLLECTED == 0 {
            self.first_sample();
        }
    }
    #[cold]
    fn first_sample(&self) {
        self.state.fetch_or(COLLECTED | CHECK, AcqRel);
        if let Some(instance) = self.instance.upgrade() {
            instance.mark();
        }
    }

    /// None when it has no data: it was never collected, or all of it was rotated away.
    pub fn span(&self) -> Option<Span> {
        self.retention().map(|Retention { first, last }| Span {
            first,
            last,
            collected: self.has(LIVE) && self.has(COLLECTED),
        })
    }
    /// Collectors ask not to show it unless a query names it.
    pub fn is_hidden(&self) -> bool {
        self.has(HIDDEN)
    }

    pub(crate) fn is_described_by(&self, description: &DimensionDescription) -> bool {
        self.uuid == description.uuid
            && self.name == description.name
            && self.algorithm == description.algorithm
            && self.is_hidden() == description.hidden
    }
    fn has(&self, flag: u8) -> bool {
        self.state.load(Relaxed) & flag != 0
    }
    fn retention(&self) -> Option<Retention> {
        self.retention.load()
    }
    pub(crate) fn is_live(&self) -> bool {
        self.has(LIVE)
    }
    pub(crate) fn is_only_in_higher_tiers(&self) -> bool {
        self.has(NOT_IN_TIER0)
    }
    /// Nothing is left of it, and nobody can add to it. Decided under the lock of the instance, where metrics become live.
    pub(crate) fn is_gone(&self) -> bool {
        self.retention().is_none() && self.state.load(Relaxed) & (LIVE | CHECK) == 0
    }
    pub(crate) fn hide(&self) {
        self.state.fetch_or(HIDDEN, AcqRel);
    }

    /// Its samples ended, until the next one.
    pub(crate) fn stop(&self) {
        if self.has(COLLECTED) {
            self.state.fetch_or(CHECK, AcqRel);
            self.forget_sample();
        }
    }
    /// The next sample counts as the first one again.
    fn forget_sample(&self) {
        let before = self.state.fetch_and(!COLLECTED, AcqRel);
        if before & COLLECTED != 0
            && let Some(instance) = self.instance.upgrade()
        {
            instance.expect_sample();
        }
    }
    /// Its next sample is the first one.
    pub(crate) fn expects_sample(&self) -> bool {
        self.state.load(Relaxed) & (LIVE | COLLECTED) == LIVE
    }
    /// Its dimension is gone.
    pub(crate) fn archive(&self) {
        self.state.fetch_or(CHECK, AcqRel);
        self.state.fetch_and(!(LIVE | COLLECTED), AcqRel);
    }
    pub(crate) fn request_check(&self) {
        self.state.fetch_or(CHECK, AcqRel);
    }
    /// Reads the retention again when somebody asked for it, or `always`.
    pub(crate) fn check(&self, backend: &dyn Backend, host: &Uuid, always: bool) {
        // Cleared first: who asks from now on is served the next time.
        let asked = self.state.fetch_and(!CHECK, AcqRel) & CHECK != 0;
        if !asked && !always {
            return;
        }
        let stored = backend.stored(host, &self.uuid);
        self.retention.store(stored.map(|s| s.retention));
        match stored {
            Some(stored) if !stored.in_tier0 && !self.has(LIVE) => {
                self.state.fetch_or(NOT_IN_TIER0, AcqRel);
            }
            Some(_) => {
                self.state.fetch_and(!NOT_IN_TIER0, AcqRel);
            }
            // Its sample is not stored yet, or was a gap: the next one asks again.
            None => self.forget_sample(),
        }
    }
}
