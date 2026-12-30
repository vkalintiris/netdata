// SPDX-License-Identifier: GPL-3.0-or-later
//! Enable, Disable and Restart of a template: its policy is saved, and the daemon tells each of its jobs.

use nd_functions::{Invocation, Reply, status};
use nd_plugin_proto::dyncfg::ConfigType;
use uuid::Uuid;

use crate::audit::log_user_action;
use crate::call::Step;
use crate::daemon::message;
use crate::node::{Action, is_job_of};
use crate::service::{Effect, State};

const NOT_FOUND: &str = "dyncfg functions intercept: id is not found";

/// A command on a template, for when its policy is saved.
struct TemplateRequest {
    id: String,
    action: Action,
    command: String,
    source: String,
    transaction: Uuid,
}

impl State {
    pub(crate) fn on_template(
        &mut self,
        call: &Invocation,
        command: &str,
        id: &str,
        action: Action,
        effects: &mut Vec<Effect>,
    ) -> Step {
        let request = TemplateRequest {
            id: id.to_string(),
            action,
            command: command.to_string(),
            source: call.source.clone(),
            transaction: call.transaction,
        };
        if action == Action::Restart {
            return Step::Answer(self.apply_template(&request, effects));
        }
        self.in_turn(id, effects, move |state, effects| {
            state.set_policy(request, effects)
        })
    }

    /// The jobs are told when the policy is on the disk; until then one that registers follows the old one.
    fn set_policy(&mut self, request: TemplateRequest, effects: &mut Vec<Effect>) -> Step {
        let disabled = request.action == Action::Disable;
        let id = request.id.clone();
        let Some(node) = self.nodes.get_mut(&id) else {
            return Step::Answer(message(status::NOT_FOUND, NOT_FOUND));
        };
        if node.saved.user_disabled == disabled {
            return Step::Answer(self.apply_template(&request, effects));
        }
        let before = node.saved.clone();
        node.saved.user_disabled = disabled;
        let new = !self.files.is_present(&id);
        let op = self.files.save(&id, node);
        let policy = std::mem::replace(&mut node.saved, before);
        let failed = || message(500, "could not save template policy");
        let Some(op) = op else {
            return Step::Answer(failed());
        };
        node.let_go = false;
        let of = id.clone();
        Step::Write(
            id,
            op,
            Box::new(move |state, stored, effects| {
                if !stored {
                    state.not_stored(&of, new);
                    return failed();
                }
                if let Some(node) = state.nodes.get_mut(&of) {
                    node.saved = policy;
                }
                state.apply_template(&request, effects)
            }),
        )
    }

    /// What is saved as the policy of a template, applied to its jobs.
    fn apply_template(&mut self, request: &TemplateRequest, effects: &mut Vec<Effect>) -> Reply {
        let (id, action) = (request.id.as_str(), request.action);
        let Some(node) = self.nodes.get(id) else {
            return message(status::NOT_FOUND, NOT_FOUND);
        };
        log_user_action(
            node.kind,
            id,
            action,
            None,
            &request.command,
            &request.source,
            request.transaction,
        );
        self.apply_to_jobs(id, action, effects);
        message(status::OK, "applied to all template job")
    }

    pub(crate) fn apply_to_jobs(
        &mut self,
        template: &str,
        action: Action,
        effects: &mut Vec<Effect>,
    ) {
        let Some(node) = self.nodes.get(template) else {
            return;
        };
        let template_disabled = node.saved.user_disabled;
        if node.binding().is_some() {
            return self.restore_children(template, Some(action), effects);
        }
        let jobs: Vec<(String, bool)> = self
            .nodes
            .iter()
            .filter(|(job, n)| n.kind == ConfigType::Job && is_job_of(job, template))
            .map(|(job, n)| (job.clone(), n.saved.user_disabled))
            .collect();
        for (job, disabled) in jobs {
            let action = match action {
                Action::Enable if disabled || template_disabled => Action::Disable,
                other => other,
            };
            effects.extend(self.replay(&job, action));
        }
    }
}
