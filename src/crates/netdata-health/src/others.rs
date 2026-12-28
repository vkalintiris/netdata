// SPDX-License-Identifier: GPL-3.0-or-later
//! What an answer about alerts needs of those of `alerts.d`. Their crate knows this one, not the other way round, and a build can
//! be without it.

use std::collections::HashSet;
use std::sync::OnceLock;

use netdata_health_engine::answers::definition::Definition;
use netdata_health_engine::answers::history::Transition;
use netdata_health_engine::answers::list::Alert;

use crate::page::{Answer, Request};

/// The transitions that a question is about.
pub enum Which {
    /// All of some nodes and of a time in seconds, both ends included, the newest first.
    Of {
        nodes: HashSet<[u8; 16]>,
        after: i64,
        before: i64,
    },
    /// The one with this id.
    One([u8; 16]),
}

/// The alerts of a node in short.
#[derive(Clone, Copy, Default)]
pub struct Sums {
    pub clear: u32,
    pub warning: u32,
    pub critical: u32,
    /// Another number when there are other alerts, or their rules say something else.
    pub alerts: u32,
    /// Another number after each transition.
    pub transitions: u32,
}

/// Who answers for the alerts of `alerts.d`. But for `stop` and `configure`, it is called while C may hold any lock. But for `stop`,
/// it does not wait for a run of the rules.
pub trait OtherAlerts: Send + Sync {
    /// Without a recipient if the rule names none. `goes_on` is asked after each row of the log, and ends it with `false`.
    fn transitions(
        &self,
        which: &Which,
        goes_on: &dyn Fn() -> bool,
        visit: &mut dyn FnMut(Transition<'_>),
    );

    fn definition(&self, id: [u8; 16]) -> Option<Definition>;

    /// The alerts of a node as they are now.
    fn alerts(&self, node: &[u8; 16], visit: &mut dyn FnMut(&Alert<'_>));

    /// How many of them there are, and numbers that change with them.
    fn sums(&self, node: &[u8; 16]) -> Sums;

    /// Does what somebody wants on the configuration page.
    fn configure(&self, request: &Request<'_>) -> Answer;

    /// The computer slept: for some time there is no run, and it does not count.
    fn pause(&self);

    /// Stores the state. No run comes after it. It waits for the one that goes on.
    fn stop(&self);
}

static OTHERS: OnceLock<&'static dyn OtherAlerts> = OnceLock::new();

/// Only the first call counts.
pub fn set(others: &'static dyn OtherAlerts) {
    OTHERS.get_or_init(|| others);
}

/// Nothing in a build without them.
pub(crate) fn sums(node: &[u8; 16]) -> Sums {
    get().map(|others| others.sums(node)).unwrap_or_default()
}

pub(crate) fn get() -> Option<&'static dyn OtherAlerts> {
    OTHERS.get().copied()
}
