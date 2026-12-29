// SPDX-License-Identifier: GPL-3.0-or-later
//! What the daemon charts about the rules.

use crate::{mail::Sent, published::Published};
use netdata_alert_rules::settings::Level;
use std::{
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::Duration,
};

/// The counts are since the daemon started; the others are of now.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Figures {
    /// Runs of the rules, and the time that they took: the busy time of their thread.
    pub runs: u64,
    pub busy_us: u64,
    pub queries: u64,
    pub failed_queries: u64,
    pub transitions: u64,
    /// Notification scripts that ended, and those of them that failed.
    pub messages: u64,
    pub failed_messages: u64,
    pub rules: u64,
    pub pending: u64,
    pub clear: u64,
    pub warning: u64,
    pub critical: u64,
}

#[derive(Default)]
pub(crate) struct Counters {
    runs: AtomicU64,
    busy_us: AtomicU64,
    queries: AtomicU64,
    failed_queries: AtomicU64,
    transitions: AtomicU64,
    messages: AtomicU64,
    failed_messages: AtomicU64,
}

impl Counters {
    pub(crate) fn run(&self, time: Duration) {
        self.runs.fetch_add(1, Relaxed);
        let us = u64::try_from(time.as_micros()).unwrap_or(u64::MAX);
        self.busy_us.fetch_add(us, Relaxed);
    }

    pub(crate) fn query(&self, is_good: bool) {
        self.queries.fetch_add(1, Relaxed);
        self.failed_queries.fetch_add(u64::from(!is_good), Relaxed);
    }

    pub(crate) fn transition(&self) {
        self.transitions.fetch_add(1, Relaxed);
    }

    pub(crate) fn sent(&self, sent: &[Sent]) {
        let failed = sent.iter().filter(|one| one.code != 0).count();
        self.messages.fetch_add(sent.len() as u64, Relaxed);
        self.failed_messages.fetch_add(failed as u64, Relaxed);
    }

    pub(crate) fn figures(&self, published: &Published) -> Figures {
        let mut figures = Figures {
            runs: self.runs.load(Relaxed),
            busy_us: self.busy_us.load(Relaxed),
            queries: self.queries.load(Relaxed),
            failed_queries: self.failed_queries.load(Relaxed),
            transitions: self.transitions.load(Relaxed),
            messages: self.messages.load(Relaxed),
            failed_messages: self.failed_messages.load(Relaxed),
            rules: published
                .groups
                .iter()
                .map(|group| group.rules.len() as u64)
                .sum(),
            ..Figures::default()
        };
        for one in published.alerts() {
            *match one.alert.told {
                Level::Clear if one.alert.is_pending() => &mut figures.pending,
                Level::Clear => &mut figures.clear,
                Level::Warning => &mut figures.warning,
                Level::Critical => &mut figures.critical,
            } += 1;
        }
        figures
    }
}
