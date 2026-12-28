// SPDX-License-Identifier: GPL-3.0-or-later
//! What an answer about alerts needs of those of `alerts.d`. Their crate knows this one, not the other way round, and a build can
//! be without it.

use std::collections::HashSet;
use std::sync::OnceLock;

use netdata_health_engine::answers::definition::Definition;
use netdata_health_engine::answers::history::Transition;
use netdata_health_engine::answers::list::Alert;

/// The transitions that a question is about.
pub enum Which<'a> {
    /// All of some nodes and of a time in seconds, both ends included, the newest first.
    Of {
        nodes: HashSet<[u8; 16]>,
        after: i64,
        before: i64,
        /// Empty for all.
        context: &'a [u8],
        alert: &'a [u8],
    },
    /// The one with this id.
    One([u8; 16]),
}

/// Who answers for the alerts of `alerts.d`. It is called while C may hold any lock, and does not wait for a run of the rules.
pub trait OtherAlerts: Send + Sync {
    /// Without a recipient if the rule names none.
    fn transitions(&self, which: &Which<'_>, visit: &mut dyn FnMut(Transition<'_>));

    fn definition(&self, id: [u8; 16]) -> Option<Definition>;

    /// The alerts of a node as they are now.
    fn alerts(&self, node: &[u8; 16], visit: &mut dyn FnMut(&Alert<'_>));
}

static OTHERS: OnceLock<&'static dyn OtherAlerts> = OnceLock::new();

/// Only the first call counts.
pub fn set(others: &'static dyn OtherAlerts) {
    OTHERS.get_or_init(|| others);
}

pub(crate) fn get() -> Option<&'static dyn OtherAlerts> {
    OTHERS.get().copied()
}
