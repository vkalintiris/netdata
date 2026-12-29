// SPDX-License-Identifier: GPL-3.0-or-later
//! What Cloud has still to hear of each node, and when. Times are those of the clock of [`Nodes`](crate::Nodes).

use std::collections::HashMap;
use std::time::Duration;

use uuid::Uuid;

/// Due at once means with the next second, so that changes which come together make one message.
pub(crate) const SOON: Duration = Duration::from_secs(1);
/// What changes often waits so long for more changes.
pub(crate) const SETTLE: Duration = Duration::from_secs(30);

/// The most manifests in one pass: when a parent restarts, all its nodes have one.
const MANIFESTS_PER_PASS: usize = 20;
/// The most checks of contexts in one pass. A node can answer with hundreds of kilobytes.
const CHECKS_PER_PASS: usize = 50;

/// What is to be told of a node. In this order, since Cloud must know a node before the rest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum What {
    State,
    Info,
    Collectors,
    Manifest,
    Check,
}

const ALL: [What; 5] = [
    What::State,
    What::Info,
    What::Collectors,
    What::Manifest,
    What::Check,
];

#[derive(Debug, Default)]
pub(crate) struct Node {
    due: [Option<Duration>; ALL.len()],
    /// Cloud asked for the state, so it gets it also in the middle of a replication.
    pub(crate) state_is_asked: bool,
    /// The user changed the node: tell it although it is offline.
    pub(crate) info_is_wanted: bool,
    /// Of the labels in the last message.
    pub(crate) labels_sent: Option<u64>,
    /// The connection of the last manifest, and the hash of its content.
    pub(crate) manifest_sent: Option<(u64, u64)>,
    /// The hash that Cloud has of the contexts. None to send them all.
    pub(crate) contexts_there: Option<u64>,
    /// The claim under which an id was asked for.
    pub(crate) asked_under: Option<Uuid>,
    /// How often an id was asked for on this connection, without an answer.
    pub(crate) times_asked: u32,
    /// Cloud heard on this connection that the node is not live, because it has no data yet.
    pub(crate) is_told_to_wait: bool,
    /// Removed from Cloud. It stays away until a child connects.
    pub(crate) is_unregistered: bool,
}

impl Node {
    fn slot(&mut self, what: What) -> Option<&mut Option<Duration>> {
        self.due.get_mut(what as usize)
    }

    /// Replaces the time that was there.
    pub(crate) fn set(&mut self, what: What, at: Duration) {
        if let Some(due) = self.slot(what) {
            *due = Some(at);
        }
    }

    /// An earlier time stays.
    pub(crate) fn arm(&mut self, what: What, at: Duration) {
        if let Some(due) = self.slot(what) {
            *due = Some(due.map_or(at, |known| known.min(at)));
        }
    }

    pub(crate) fn clear(&mut self, what: What) {
        if let Some(due) = self.slot(what) {
            *due = None;
        }
    }
}

/// A node that was removed here, and Cloud does not know it yet.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Farewell {
    pub(crate) node_id: Uuid,
    pub(crate) hops: i32,
    pub(crate) claim: Option<Uuid>,
}

#[derive(Debug, Default)]
pub(crate) struct Board {
    /// By machine GUID.
    nodes: HashMap<Uuid, Node>,
    pub(crate) farewells: Vec<Farewell>,
    /// The number of the connection for which this is, and whether it is there.
    pub(crate) connection: u64,
    pub(crate) is_online: bool,
    pub(crate) takes_data: bool,
    /// The claim changed since the start: an answer of Cloud can still be for the one before.
    pub(crate) was_claimed_again: bool,
    /// When the thread looks next.
    wake: Duration,
    last_pass: Duration,
}

impl Board {
    pub(crate) fn node(&mut self, guid: Uuid) -> &mut Node {
        self.nodes.entry(guid).or_default()
    }

    #[cfg(test)]
    pub(crate) fn has(&self, guid: &Uuid) -> bool {
        self.nodes.contains_key(guid)
    }

    pub(crate) fn remove(&mut self, guid: &Uuid) {
        self.nodes.remove(guid);
    }

    pub(crate) fn nodes(&mut self) -> impl Iterator<Item = &mut Node> {
        self.nodes.values_mut()
    }

    /// The connection was lost or replaced.
    pub(crate) fn forget_connection(&mut self) {
        for node in self.nodes.values_mut() {
            node.clear(What::Check);
            node.state_is_asked = false;
            node.times_asked = 0;
            node.is_told_to_wait = false;
        }
    }

    /// Whether it can be sent now. States and new nodes do not depend on the scope.
    fn is_open(&self, what: What) -> bool {
        match what {
            What::State => self.is_online,
            _ => self.takes_data,
        }
    }

    /// Takes what is due, in the order in which it is to be sent.
    pub(crate) fn take_due(&mut self, now: Duration) -> Vec<(What, Uuid)> {
        self.last_pass = now;
        let mut due = Vec::new();
        for what in ALL.into_iter().filter(|what| self.is_open(*what)) {
            let of_this = self.nodes.iter().filter_map(|(guid, node)| {
                let at = (*node.due.get(what as usize)?)?;
                (at <= now).then_some((at, *guid))
            });
            let mut of_this: Vec<_> = of_this.collect();
            of_this.sort_unstable();
            match what {
                What::Manifest => of_this.truncate(MANIFESTS_PER_PASS),
                What::Check => of_this.truncate(CHECKS_PER_PASS),
                _ => {}
            }
            due.extend(of_this.into_iter().map(|(_, guid)| (what, guid)));
        }
        for (what, guid) in &due {
            if let Some(node) = self.nodes.get_mut(guid) {
                node.clear(*what);
            }
        }
        due
    }

    fn next_due(&self) -> Option<Duration> {
        let of_nodes = ALL
            .into_iter()
            .filter(|what| self.is_open(*what))
            .filter_map(|what| {
                let times = self.nodes.values();
                times.filter_map(|node| *node.due.get(what as usize)?).min()
            });
        let farewell = (self.is_online && !self.farewells.is_empty()).then_some(Duration::ZERO);
        of_nodes.chain(farewell).min()
    }

    /// When to look next. What a pass left behind waits a second.
    fn next_look(&self) -> Option<Duration> {
        self.next_due().map(|at| {
            if at <= self.last_pass {
                self.last_pass + SOON
            } else {
                at
            }
        })
    }

    /// Remembers that the thread sleeps until then.
    pub(crate) fn plan(&mut self) -> Option<Duration> {
        let next = self.next_look();
        self.wake = next.unwrap_or(Duration::MAX);
        next
    }

    pub(crate) fn is_due_before_wake(&self) -> bool {
        self.next_look().is_some_and(|at| at < self.wake)
    }
}
