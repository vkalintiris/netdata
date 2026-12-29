// SPDX-License-Identifier: GPL-3.0-or-later
//! The interface between the alerts of `health.d` and those of `alerts.d`, which another crate evaluates. The daemon connects them
//! ([`Health::set_others`](crate::Health::set_others)), and works without the others.
//!
//! What the others need of this crate: [`Health::is_taken`](crate::Health::is_taken), [`Health::is_silenced`](crate::Health),
//! and for Netdata Cloud `hold_cloud`, `queue_change`, `send_again` and `is_cloud_listening`.

use std::collections::HashSet;

use netdata_health_engine::answers::definition::Definition;
use netdata_health_engine::answers::history::Transition;
use netdata_health_engine::answers::list::Alert;

use crate::Health;

/// The transitions that a question is about.
#[derive(Clone, Debug)]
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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sums {
    pub clear: u32,
    pub warning: u32,
    pub critical: u32,
    /// Another number when there are other alerts, or their rules say something else.
    pub alerts: u32,
    /// Another number after each transition.
    pub transitions: u32,
}

/// Who answers for the alerts of `alerts.d`. But for `stop`, it does not wait for a run of the rules. No lock of this crate is held
/// during a call.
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

    /// The computer slept: for some time there is no run, and it does not count.
    fn pause(&self);

    /// Stores the state. No run comes after it. It waits for the one that goes on.
    fn stop(&self);
}

impl Health {
    /// Nothing without them.
    pub(crate) fn sums_of_others(&self, node: &[u8; 16]) -> Sums {
        self.others()
            .map(|others| others.sums(node))
            .unwrap_or_default()
    }
}
