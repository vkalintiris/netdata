// SPDX-License-Identifier: GPL-3.0-or-later
//! What is known of a host besides its alerts. Any thread may ask for it or change it, and none waits for an evaluation.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU32, AtomicU64, Ordering};

use crate::entry::lock;
use crate::interface::Counts;
use crate::settings;

/// The number of the last round over all hosts.
static ROUND: AtomicU64 = AtomicU64::new(0);

pub(crate) fn begin_round() {
    ROUND.fetch_add(1, Ordering::Relaxed);
}

#[derive(Default)]
pub(crate) struct Life {
    /// The host may have alerts. Who sets it to false deletes them after that, so who attaches one asks under the lock of the engine.
    is_on: AtomicBool,
    /// The settings of the Agent count for it. The log is read next.
    has_settings: AtomicBool,
    /// The log was read, so there can be alerts. It stays so.
    has_begun: AtomicBool,
    /// What changed since the health thread took the changes.
    changes: AtomicU8,
    /// No evaluation before this time; 0 if nobody asked for that.
    postponed_until: AtomicI64,
    /// In seconds, 0 until it is known.
    log_retention: AtomicU32,
    seen_in_round: AtomicU64,
    /// Of the last pass.
    counts: Mutex<Option<Counts>>,
}

/// Something changed on which it depends which alerts there are.
#[derive(Clone, Copy)]
pub(crate) struct Changes(u8);

impl Changes {
    /// In a chart, whose flags say more.
    pub(crate) const CHART: Self = Self(1);

    /// The labels of the host: all alerts are made anew.
    pub(crate) const LABELS: Self = Self(2);

    pub(crate) fn is_none(self) -> bool {
        self.0 == 0
    }

    pub(crate) fn has(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }
}

impl Life {
    pub(crate) fn switch(&self, is_on: bool) {
        self.is_on.store(is_on, Ordering::Release);
    }

    pub(crate) fn is_on(&self) -> bool {
        self.is_on.load(Ordering::Acquire)
    }

    pub(crate) fn begin(&self) {
        self.has_begun.store(true, Ordering::Release);
    }

    pub(crate) fn has_settings(&self) -> bool {
        self.has_settings.load(Ordering::Acquire)
    }

    pub(crate) fn has_begun(&self) -> bool {
        self.has_begun.load(Ordering::Acquire)
    }

    /// Whether charts of the host have alerts, if rules fit them.
    pub(crate) fn is_in_use(&self) -> bool {
        self.is_on() && self.has_begun()
    }

    /// Who changed a chart marks that first.
    pub(crate) fn note(&self, change: Changes) {
        self.changes.fetch_or(change.0, Ordering::Release);
    }

    /// Before the caller looks at the charts: what is noted from now on is for the next time.
    pub(crate) fn take_changes(&self) -> Changes {
        Changes(self.changes.swap(0, Ordering::Acquire))
    }

    pub(crate) fn is_changed(&self) -> bool {
        Changes(self.changes.load(Ordering::Acquire)).has(Changes::CHART)
    }

    pub(crate) fn postpone(&self, until: i64) {
        self.postponed_until.store(until, Ordering::Release);
    }

    pub(crate) fn postponed_until(&self) -> i64 {
        self.postponed_until.load(Ordering::Acquire)
    }

    /// Ends the delay that the caller has seen. Returns false if a new connection has asked for another one since then.
    pub(crate) fn resume(&self, seen: i64) -> bool {
        self.postponed_until
            .compare_exchange(seen, 0, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
    }

    pub(crate) fn set_log_retention(&self, seconds: u32) {
        self.log_retention.store(seconds, Ordering::Release);
    }

    pub(crate) fn log_retention(&self) -> u32 {
        self.log_retention.load(Ordering::Acquire)
    }

    /// From now on the settings of the Agent count for the host. Returns the retention of its log: a child has that of `stream.conf`
    /// since it connected.
    pub(crate) fn take_settings(&self) -> u32 {
        let of_agent = settings::get().log_retention;
        let retention = self
            .log_retention
            .compare_exchange(0, of_agent, Ordering::AcqRel, Ordering::Acquire)
            .map_or_else(|own| own, |_| of_agent);
        self.has_settings.store(true, Ordering::Release);
        retention
    }

    /// The host has alerts in this round, or a child has just come or gone.
    pub(crate) fn see(&self) {
        self.seen_in_round
            .store(ROUND.load(Ordering::Relaxed), Ordering::Relaxed);
    }

    pub(crate) fn rounds_since_seen(&self) -> u64 {
        ROUND
            .load(Ordering::Relaxed)
            .wrapping_sub(self.seen_in_round.load(Ordering::Relaxed))
    }

    pub(crate) fn show(&self, counts: Counts) {
        *lock(&self.counts) = Some(counts);
    }

    pub(crate) fn counts(&self) -> Option<Counts> {
        *lock(&self.counts)
    }
}
