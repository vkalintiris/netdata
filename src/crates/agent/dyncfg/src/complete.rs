// SPDX-License-Identifier: GPL-3.0-or-later
//! The owner's answer to a command of a user: what it means, and what is saved because of it.

use nd_functions::{Reply, status};
use nd_plugin_proto::dyncfg::{SourceType, Status};

use crate::audit::Logged;
use crate::call::{Asked, Pending, Step};
use crate::daemon::message;
use crate::node::{ACCEPTED_DISABLED, Action, Node, is_success, sanitize_cmds, status_of};
use crate::registration::Stage;
use crate::restore::UNPROCESSABLE;
use crate::service::{Effect, State};

const CONTENT_TYPE: &str = "application/json";

/// What [`State::completed`] needs of the command.
struct Done {
    logged: Logged,
    asked: Option<Asked>,
    /// The registration had not taken its settings, and an Update has corrected that.
    corrected: bool,
}

impl State {
    /// Stores what the owner accepted as the user's settings of `id`.
    pub(crate) fn save_change(
        &mut self,
        id: &str,
        code: u16,
        pending: &Pending,
        effects: &mut Vec<Effect>,
        then: impl FnOnce(&mut State, bool, &mut Vec<Effect>) -> Reply + Send + 'static,
    ) -> Step {
        let change = |node: &mut Node| {
            node.cmds = sanitize_cmds(node.kind, SourceType::Dyncfg, node.cmds);
            node.saved.source.clone_from(&pending.source);
            node.saved.payload.clone_from(&pending.payload);
            node.saved.content_type = CONTENT_TYPE.to_string();
            node.saved.invalid_payload = false;
            node.saved.status = status_of(code);
            node.saved.source_type = SourceType::Dyncfg;
            if pending.child.is_some() {
                node.saved.user_disabled = false;
            }
            let latest = node.current.status;
            node.adopted(code);
            // a report between the command and its answer stands
            if pending.asked.is_some() && pending.child.is_none() && node.reports != pending.reports
            {
                node.current.status = latest;
            }
        };
        self.store(id, change, effects, then)
    }

    /// The owner answered a command that changes something.
    pub(crate) fn complete(
        &mut self,
        pending: Pending,
        mut reply: Reply,
        effects: &mut Vec<Effect>,
    ) -> Step {
        let changed = || Step::Answer(message(status::SERVICE_UNAVAILABLE, "registration changed"));
        let id = pending.id.clone();
        let id = id.as_str();
        if !self.is_current(&pending) {
            return changed();
        }
        if pending.action == Action::Add {
            return self.complete_add(reply, pending, effects);
        }
        if pending.as_decision {
            reply = self.disabled_by_decision(&pending, reply.status);
        }

        let Some(node) = self.nodes.get_mut(id) else {
            return changed();
        };
        let action = pending.action;
        let mut done = Done {
            logged: Logged::of(node.kind, &pending),
            asked: pending.asked,
            corrected: false,
        };
        if !is_success(reply.status) {
            return Step::Answer(self.completed(&done, reply, effects));
        }
        let failed = || message(500, "could not save configuration");
        match action {
            Action::Update => {
                let code = reply.status;
                if let Some(r) = node.registration_mut() {
                    done.corrected = r.stage != Stage::Adopted;
                    r.stage = Stage::Adopted;
                }
                self.save_change(
                    id,
                    code,
                    &pending,
                    effects,
                    move |state, stored, effects| {
                        let reply = if stored { reply } else { failed() };
                        state.completed(&done, reply, effects)
                    },
                )
            }
            Action::Enable | Action::Disable => {
                if let Some(r) = node.registration_mut() {
                    r.disable_requested = false;
                }
                let disabled = action == Action::Disable;
                if node.saved.user_disabled == disabled {
                    return Step::Answer(self.completed(&done, reply, effects));
                }
                self.store(
                    id,
                    |node| node.saved.user_disabled = disabled,
                    effects,
                    move |state, stored, effects| {
                        let reply = if stored { reply } else { failed() };
                        state.completed(&done, reply, effects)
                    },
                )
            }
            Action::Remove => self.remove_saved(id, effects, move |state, removed, effects| {
                if removed {
                    done.logged.log(&reply);
                    return reply;
                }
                let refused = message(500, "could not remove saved configuration");
                state.completed(&done, refused, effects)
            }),
            _ => Step::Answer(self.completed(&done, reply, effects)),
        }
    }

    /// Whether the answer is one to what was asked last of the present registration.
    fn is_current(&self, pending: &Pending) -> bool {
        let Some(node) = self.nodes.get(&pending.id) else {
            return false;
        };
        match (pending.asked, node.registration()) {
            (None, None) => true,
            (Some(asked), Some(r)) => {
                let last =
                    pending.child.is_some() || r.edit.is_some_and(|e| e.revision == asked.revision);
                r.binding == asked.binding && r.is_of(self.template_binding(&pending.id)) && last
            }
            _ => false,
        }
    }

    /// The answer to a Disable that was sent as a decision. The job is disabled too when the plugin refuses its
    /// settings.
    fn disabled_by_decision(&mut self, pending: &Pending, code: u16) -> Reply {
        let revision = pending.asked.map(|a| a.revision);
        let accepted = code == ACCEPTED_DISABLED;
        let rejected = code == UNPROCESSABLE;
        if let Some(node) = self.nodes.get_mut(&pending.id)
            && let Some(r) = node.registration_mut()
        {
            let is_last = revision == Some(r.revision);
            if !accepted && !rejected {
                if is_last {
                    r.stage = Stage::Uncertain;
                }
            } else {
                r.disable_requested = false;
                if is_last {
                    r.deadline = None;
                    r.stage = if rejected {
                        Stage::Blocked
                    } else {
                        Stage::Adopted
                    };
                    node.plugin_rejected = rejected;
                    if node.reports == pending.reports {
                        node.current.status = if rejected {
                            Status::Failed
                        } else {
                            Status::Disabled
                        };
                    }
                }
            }
        }
        if accepted || rejected {
            message(status::OK, "disabled")
        } else {
            message(status::SERVICE_UNAVAILABLE, "disable not confirmed")
        }
    }

    /// What ends a command that changes something, after what it saved is on the disk.
    fn completed(&mut self, done: &Done, reply: Reply, effects: &mut Vec<Effect>) -> Reply {
        done.logged.log(&reply);
        let (id, action) = (done.logged.id.as_str(), done.logged.action);
        let has_template = self.template_binding(id).is_some();
        if let Some(asked) = done.asked
            && let Some(node) = self.nodes.get_mut(id)
            && let Some(r) = node.registration_mut()
            && r.binding == asked.binding
        {
            // not what a later command has set while this one waited for the disk
            if r.edit.is_some_and(|e| e.revision <= asked.revision) {
                r.edit = None;
            }
            let toggled = matches!(action, Action::Enable | Action::Disable);
            // the template's policy changed while the command was on its way
            if has_template
                && r.revision != asked.revision
                && (done.corrected || toggled || r.policy_pending)
            {
                effects.extend(self.apply_policy(id, Action::Enable));
            }
        }
        reply
    }
}
