// SPDX-License-Identifier: GPL-3.0-or-later
//! Changes of what is saved: at once in memory, then on the disk, one after the other for each configuration.

use nd_functions::{Reply, Responder};
use nd_plugin_proto::dyncfg::Cmds;

use crate::call::{Step, Turn};
use crate::node::{Current, Node, Saved, template_of};
use crate::service::{Effect, State};

/// A configuration before a command changed it.
struct Before {
    saved: Saved,
    cmds: Cmds,
    current: Current,
    restart_required: bool,
    plugin_rejected: bool,
    registrations: u64,
    reports: u64,
}

impl Before {
    fn of(node: &Node) -> Self {
        Self {
            saved: node.saved.clone(),
            cmds: node.cmds,
            current: node.current.clone(),
            restart_required: node.restart_required,
            plugin_rejected: node.plugin_rejected,
            registrations: node.registrations,
            reports: node.reports,
        }
    }

    /// Takes the change back, but not what the owner said since.
    fn put_back(self, node: &mut Node) {
        node.saved = self.saved;
        if node.registrations != self.registrations {
            return;
        }
        let status = node.current.status;
        node.current = self.current;
        if node.reports != self.reports {
            node.current.status = status;
        }
        node.cmds = self.cmds;
        node.restart_required = self.restart_required;
        node.plugin_rejected = self.plugin_rejected;
    }
}

impl State {
    /// Runs `turn` now, or after the commands that change the file of `id`. So a file has only what was saved before
    /// it, and what a failed write takes back is not the change of another command.
    pub(crate) fn in_turn(
        &mut self,
        id: &str,
        effects: &mut Vec<Effect>,
        turn: impl FnOnce(&mut Self, &mut Vec<Effect>) -> Step + Send + 'static,
    ) -> Step {
        if self.writing.contains_key(id) {
            Step::Later(id.to_string(), Box::new(turn))
        } else {
            turn(self, effects)
        }
    }

    /// The next command that waits for the file of `id`. After the last one nobody waits any more.
    pub(crate) fn next_turn(&mut self, id: &str) -> Option<(Turn, Responder)> {
        let next = self.writing.get_mut(id)?.pop_front();
        if next.is_none() {
            self.writing.remove(id);
        }
        next
    }

    /// Changes what `id` has saved, at once, so that an owner that registers it meanwhile gets the new settings, and
    /// writes it. The change is taken back when the disk does not take it.
    pub(crate) fn store(
        &mut self,
        id: &str,
        change: impl FnOnce(&mut Node),
        effects: &mut Vec<Effect>,
        then: impl FnOnce(&mut State, bool, &mut Vec<Effect>) -> Reply + Send + 'static,
    ) -> Step {
        let new = !self.files.is_present(id);
        let Some(node) = self.nodes.get_mut(id) else {
            return Step::Answer(then(self, false, effects));
        };
        let before = Before::of(node);
        change(node);
        let Some(op) = self.files.save(id, node) else {
            before.put_back(node);
            return Step::Answer(then(self, false, effects));
        };
        node.let_go = false;
        let id = id.to_string();
        let of = id.clone();
        Step::Write(
            id,
            op,
            Box::new(move |state, stored, effects| {
                if !stored {
                    if let Some(node) = state.nodes.get_mut(&of) {
                        before.put_back(node);
                    }
                    state.not_stored(&of, new);
                }
                then(state, stored, effects)
            }),
        )
    }

    /// Without a file nothing stays of a configuration that its owner took back meanwhile.
    pub(crate) fn not_stored(&mut self, id: &str, new: bool) {
        if new {
            self.files.forget(id);
        }
        let gone = self
            .nodes
            .get(id)
            .is_some_and(|n| n.let_go && n.saved.saves == 0);
        if gone && !self.files.is_present(id) {
            self.discard(id);
        }
    }

    /// Which registrations `id` and its template have now.
    fn registrations(&self, id: &str) -> [Option<(u64, u64)>; 2] {
        let of = |id: &str| self.nodes.get(id).map(|n| (n.serial, n.registrations));
        [of(id), template_of(id).and_then(of)]
    }

    /// Removes the file of `id`, and then what is known of it. Its settings are hidden at once: an owner that
    /// registers it, or its template, meanwhile must not get them.
    pub(crate) fn remove_saved(
        &mut self,
        id: &str,
        effects: &mut Vec<Effect>,
        then: impl FnOnce(&mut State, bool, &mut Vec<Effect>) -> Reply + Send + 'static,
    ) -> Step {
        let Some(op) = self.files.delete(id) else {
            return Step::Answer(then(self, false, effects));
        };
        let Some(node) = self.nodes.get_mut(id) else {
            return Step::Answer(then(self, false, effects));
        };
        let saved = std::mem::take(&mut node.saved);
        node.let_go = false;
        let before = self.registrations(id);
        let id = id.to_string();
        let of = id.clone();
        Step::Write(
            id,
            op,
            Box::new(move |state, removed, effects| {
                let now = state.registrations(&of);
                if removed {
                    state.files.forget(&of);
                    // another may have its name now
                    if before.first() == now.first()
                        || state.nodes.get(&of).is_none_or(|n| n.let_go)
                    {
                        state.unlist(&of);
                        state.discard(&of);
                    }
                } else if let Some(node) = state.nodes.get_mut(&of) {
                    node.saved = saved;
                    if before != now {
                        state.offer_again(&of, effects);
                    }
                }
                then(state, removed, effects)
            }),
        )
    }
}
