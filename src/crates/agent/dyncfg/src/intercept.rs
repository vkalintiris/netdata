// SPDX-License-Identifier: GPL-3.0-or-later
//! The commands of users: whether a command is allowed now, and who has to carry it out.

use std::time::Duration;

use nd_functions::{Access, Invocation, Reply, status};
use nd_plugin_proto::dyncfg::{Cmds, ConfigType};

use crate::call::{Asked, Forward, Pending, Step};
use crate::daemon::message;
use crate::node::{Action, Node, Protocol, now_ut, template_of};
use crate::registration::{Edit, Revision, Route, Stage};
use crate::request::{Unrouted, UserCommand};
use crate::service::{Effect, State};

/// Why a command is not carried out: the code and the text of the answer.
pub(crate) struct Refusal(u16, &'static str);

const NOT_FOUND: Refusal = Refusal(
    status::NOT_FOUND,
    "dyncfg functions intercept: id is not found",
);

fn bad(text: &'static str) -> Refusal {
    Refusal(status::BAD_REQUEST, text)
}

fn forbidden(text: &'static str) -> Refusal {
    Refusal(status::FORBIDDEN, text)
}

/// The same command may be taken later, or after a repair.
fn not_now(text: &'static str) -> Refusal {
    Refusal(status::SERVICE_UNAVAILABLE, text)
}

impl From<Refusal> for Step {
    fn from(Refusal(code, text): Refusal) -> Self {
        Self::Answer(message(code, text))
    }
}

fn may(access: Access, required: Access) -> bool {
    access.0 & required.0 == required.0
}

fn unknown(id: &str, command: &str) -> Step {
    tracing::warn!(
        "DYNCFG: unknown config id '{id}' in call: '{command}'. This can happen if the plugin that registered the \
         dynamic configuration is not running now."
    );
    Step::Answer(Reply::error(status::NOT_FOUND, "Unknown config id given."))
}

impl State {
    /// `config <id> <command> [<name>]`.
    pub(crate) fn intercept(
        &mut self,
        call: &Invocation,
        command: &str,
        effects: &mut Vec<Effect>,
    ) -> Step {
        self.try_intercept(call, command, effects)
            .unwrap_or_else(Step::from)
    }

    fn try_intercept(
        &mut self,
        call: &Invocation,
        command: &str,
        effects: &mut Vec<Effect>,
    ) -> Result<Step, Refusal> {
        let user = UserCommand::parse(command, call.payload.is_some()).map_err(bad)?;
        let (action, child) = (user.action, user.child());
        let id = self.find(&user).ok_or(NOT_FOUND)?;
        if child.as_ref().is_some_and(|c| !self.is_free(&id, c)) {
            return Err(bad(
                "dyncfg functions intercept: a configuration with this name already exists",
            ));
        }
        let route = self.route_of(&id);
        self.permit(call.access, &id, &route, action)?;
        let as_decision = self.check_owner(&id, &route, child.as_deref(), action, effects)?;

        let kind = self.nodes.get(&id).ok_or(NOT_FOUND)?.kind;
        if kind == ConfigType::Template
            && matches!(action, Action::Enable | Action::Disable | Action::Restart)
        {
            return Ok(self.on_template(call, command, &id, action, effects));
        }
        if action == Action::Schema {
            let of = match kind {
                ConfigType::Job => template_of(&id),
                _ => Some(id.as_str()),
            };
            if let Some(schema) = of.and_then(|of| self.schema_of(of)) {
                return Ok(Step::Answer(schema));
            }
        }
        self.ask(call, command, user, id, route, as_decision)
    }

    /// The configuration that a command is about: for a new job to test, its template.
    fn find(&self, user: &UserCommand) -> Option<String> {
        if self.nodes.contains_key(&user.id) {
            return Some(user.id.clone());
        }
        if !matches!(user.action, Action::Test | Action::Userconfig) {
            return None;
        }
        self.template_of_new_job(&user.id).map(str::to_string)
    }

    /// The template that `id` would be a new job of.
    fn template_of_new_job(&self, id: &str) -> Option<&str> {
        let template = template_of(id)?;
        let (id, node) = self.nodes.get_key_value(template)?;
        (node.kind == ConfigType::Template).then_some(id.as_str())
    }

    /// Whether a user can add the job `child`. A job that its plugin hides while it retries it gives way.
    fn is_free(&self, template: &str, child: &str) -> bool {
        let Some(job) = self.nodes.get(child) else {
            return true;
        };
        let parent = self.nodes.get(template).and_then(Node::binding);
        let gives_way = job
            .registration()
            .is_some_and(|r| r.route == Route::Hidden && r.parent == parent && r.adding.is_none());
        gives_way && job.saved.saves == 0 && !self.files.is_present(child)
    }

    /// The configuration whose owner is asked: a job that the plugin has not published yet is reached through its
    /// template.
    fn route_of(&self, id: &str) -> String {
        let offered = self
            .nodes
            .get(id)
            .and_then(Node::registration)
            .is_some_and(|r| {
                r.route == Route::ViaTemplate && r.parent == self.template_binding(id)
            });
        let template = template_of(id).filter(|_| offered);
        template.unwrap_or(id).to_string()
    }

    fn permit(&self, access: Access, id: &str, route: &str, action: Action) -> Result<(), Refusal> {
        let node = self.nodes.get(id).ok_or(NOT_FOUND)?;
        let route = self.nodes.get(route).ok_or(NOT_FOUND)?;
        let views = matches!(action, Action::Get | Action::Schema | Action::Userconfig);
        if views && !may(access, route.view_access) {
            return Err(forbidden(
                "dyncfg: you don't have enough view permissions to execute this command",
            ));
        }
        if !views && !may(access, route.edit_access) {
            return Err(forbidden(
                "dyncfg: you don't have enough edit permissions to execute this command",
            ));
        }
        if !node.cmds.contains(action.cmd()) {
            return Err(bad(
                "dyncfg functions intercept: this command is not supported by this configuration node",
            ));
        }
        if action == Action::Add && node.kind != ConfigType::Template {
            return Err(bad(
                "dyncfg functions intercept: add command is only allowed in templates",
            ));
        }
        if action == Action::Enable && self.parent_of(id).is_some_and(|p| p.saved.user_disabled) {
            return Err(bad(
                "dyncfg functions intercept: this job belongs to disabled template",
            ));
        }
        Ok(())
    }

    /// Whether the state of the registration and of the files allows the command. `true`: a Disable that has to be
    /// sent as a decision, because the job has not taken its settings yet.
    fn check_owner(
        &mut self,
        id: &str,
        route: &str,
        child: Option<&str>,
        action: Action,
        effects: &mut Vec<Effect>,
    ) -> Result<bool, Refusal> {
        const CHANGED: &str = "registration changed";
        let node = self.nodes.get(id).ok_or(not_now(CHANGED))?;
        let r = match &node.protocol {
            Protocol::Plain => return self.check_plain(id, route, child, action).map(|()| false),
            Protocol::Withdrawn => return Err(not_now(CHANGED)),
            Protocol::Restore(r) => r,
        };
        let parent = self.template_binding(id);
        let reached = match r.route {
            Route::Published => true,
            Route::ViaTemplate => route != id,
            Route::Hidden | Route::Private => false,
        };
        if !reached || !r.is_of(parent) {
            return Err(not_now(CHANGED));
        }
        if !action.is_mutation() {
            return Ok(false);
        }
        // Disable stops a correction that runs but could not be saved
        let stage = r.stage;
        let stops = action == Action::Disable && stage == Stage::Adopted;
        let template = template_of(id).filter(|_| parent.is_some());
        let mut files = [Some(id), child, template].into_iter().flatten();
        if files.any(|id| self.files.is_unsafe(id))
            || node.saved.invalid_payload
                && !stops
                && !matches!(action, Action::Remove | Action::Update)
        {
            return Err(not_now(
                "repair the saved configuration before changing this job",
            ));
        }
        if self.is_busy(id) {
            return self.check_busy(id, action, effects);
        }
        if stage == Stage::Blocked && matches!(action, Action::Enable | Action::Restart) {
            return Err(not_now(
                "replace or remove the rejected configuration first",
            ));
        }
        Ok(false)
    }

    /// Without the restore protocol only the files can forbid a command.
    fn check_plain(
        &self,
        id: &str,
        route: &str,
        child: Option<&str>,
        action: Action,
    ) -> Result<(), Refusal> {
        const REPAIR: &str = "repair the saved configuration and restart the Agent before retrying";
        let node = self.nodes.get(id).ok_or(NOT_FOUND)?;
        // nobody is asked to make a job that cannot be saved
        if child.is_some_and(|c| self.files.is_unsafe(c)) {
            return Err(not_now(REPAIR));
        }
        // the daemon's handlers apply an edit before it is saved: refuse what cannot be saved
        if !self.nodes.get(route).is_some_and(|n| n.sync) {
            return Ok(());
        }
        let toggles = match action {
            Action::Enable | Action::Disable => {
                if node.saved.user_disabled == (action == Action::Disable) {
                    return Ok(());
                }
                true
            }
            Action::Add | Action::Update | Action::Remove => false,
            _ => return Ok(()),
        };
        let damaged = toggles && node.saved.invalid_payload;
        if self.files.is_unsafe(child.unwrap_or(id)) || damaged && !node.cmds.contains(Cmds::UPDATE)
        {
            return Err(not_now(REPAIR));
        }
        if damaged {
            return Err(not_now(
                "update the damaged configuration before changing its enabled state",
            ));
        }
        Ok(())
    }

    /// While something is open only a Disable is taken. Another command is refused, but what has no answer is
    /// repeated, so that a retry finds it settled.
    fn check_busy(
        &mut self,
        id: &str,
        action: Action,
        effects: &mut Vec<Effect>,
    ) -> Result<bool, Refusal> {
        const PENDING: Refusal = Refusal(
            status::SERVICE_UNAVAILABLE,
            "job configuration is pending, retry the command",
        );
        let now = self.now();
        let node = self.nodes.get_mut(id).ok_or(PENDING)?;
        let r = node.registration_mut().ok_or(PENDING)?;
        if action == Action::Disable && !r.is_edited(now) && r.stage != Stage::Adding {
            let as_decision = r.stage != Stage::Adopted && !r.policy_pending;
            r.policy_pending = false;
            r.deadline = None;
            return Ok(as_decision);
        }
        if r.policy_pending && r.deadline.is_none() && r.parent.is_some() {
            effects.extend(self.apply_policy(id, Action::Enable));
        } else if r.stage == Stage::Uncertain {
            effects.extend(self.repeat_decision(id));
        }
        Err(PENDING)
    }

    /// The command for the owner, with the revision that orders it if the owner has the restore protocol.
    fn ask(
        &mut self,
        call: &Invocation,
        command: &str,
        user: UserCommand,
        id: String,
        route: String,
        as_decision: bool,
    ) -> Result<Step, Refusal> {
        let (action, child) = (user.action, user.child());
        let owner = self.nodes.get(&route).and_then(|r| r.owner.clone());
        let Some(owner) = owner.filter(|_| !self.waits_for_template(&id)) else {
            return Err(not_now(
                "configuration is not registered yet, retry the command",
            ));
        };

        let until = self.now() + Duration::from_secs(call.timeout_s.max(0) as u64);
        let mut sent = command.to_string();
        let mut payload = call.payload.clone();
        let mut asked = None;
        let node = self.nodes.get(&id).ok_or(NOT_FOUND)?;
        if let Some((binding, generation)) = node
            .registration()
            .map(|r| (r.binding, r.generation.clone()))
        {
            let mut revision = None;
            if as_decision {
                if let Some(decision) = self.decide_disabled(&id) {
                    (sent, payload) = (decision.command, decision.payload);
                }
                let decided = self.nodes.get(&id).and_then(Node::registration);
                revision = decided.map(|r| r.revision);
            }
            let revision = match revision {
                Some(revision) => revision,
                None => {
                    let revision = Revision(self.next());
                    sent = format!("{command} restore-v1 {generation} {revision}");
                    revision
                }
            };
            let edit = Edit {
                action,
                revision,
                until,
            };
            if let Some(child) = &child {
                if !self.reserve_add(&id, child, &call.source, edit) {
                    return Err(not_now("could not reserve job"));
                }
            } else if action.is_mutation()
                && let Some(r) = self.nodes.get_mut(&id).and_then(Node::registration_mut)
            {
                r.revision = revision;
                r.edit = Some(edit);
            }
            asked = Some(Asked { binding, revision });
        }
        let node = self.nodes.get(&id).ok_or(NOT_FOUND)?;

        Ok(Step::Ask(Box::new(Forward {
            owner,
            route,
            command: sent,
            payload,
            pending: Pending {
                child,
                action,
                name: Some(user.name).filter(|n| !n.is_empty()),
                command: command.to_string(),
                source: call.source.clone(),
                payload: call.payload.clone(),
                access: call.access,
                transaction: call.transaction,
                asked,
                reports: node.reports,
                as_decision,
                id,
            },
        })))
    }

    /// The schema file of a configuration, as an answer.
    fn schema_of(&self, id: &str) -> Option<Reply> {
        self.schema_dirs.find(id).map(|body| {
            let mut reply = Reply::json(status::OK, body);
            reply.expires = (now_ut() / 1_000_000) as i64;
            reply
        })
    }

    /// Not offered by anyone now.
    pub(crate) fn is_orphan(&mut self, id: &str) -> bool {
        !self.is_busy(id)
            && !self.waits_for_template(id)
            && !self.nodes.get(id).is_some_and(Node::is_available)
    }

    /// `config tree`, and the commands that no `config <id>` takes.
    pub(crate) fn catch_all(&mut self, call: &Invocation, effects: &mut Vec<Effect>) -> Step {
        let (id, action, mut name) = match Unrouted::parse(&call.command) {
            Err(text) => return bad(text).into(),
            Ok(Unrouted::Tree { path, id }) => {
                return Step::Tree(Box::new(self.tree(&path, id.as_deref(), call.access)));
            }
            Ok(Unrouted::Command { id, action, name }) => (id, action, name),
        };
        let mut found = self.nodes.contains_key(&id).then(|| id.clone());
        if found.is_none()
            && let Some(template) = self.template_of_new_job(&id)
        {
            if name.is_empty() {
                name = id.get(template.len() + 1..).unwrap_or_default().to_string();
            }
            found = Some(template.to_string());
        }
        let (Some(found), Some(action)) = (found, action) else {
            return unknown(&id, &call.command);
        };

        let orphan = self.is_orphan(&found);
        let node = self.nodes.get(&found);
        match action {
            Action::Enable | Action::Disable | Action::Restart if !orphan => {
                let offered = node.and_then(Node::registration);
                if offered.is_some_and(|r| r.route == Route::ViaTemplate) {
                    return self.intercept(call, &call.command, effects);
                }
            }
            Action::Remove if orphan && found == id => {
                if !node.is_some_and(|n| may(call.access, n.edit_access)) {
                    return forbidden(
                        "dyncfg: you don't have enough edit permissions to execute this command",
                    )
                    .into();
                }
                let (of, command) = (id.clone(), call.command.clone());
                return self.in_turn(&id, effects, move |state, effects| {
                    state.remove_orphan(&of, &command, effects)
                });
            }
            Action::Get if !orphan => {
                return self.intercept(call, &format!("config {found} get"), effects);
            }
            Action::Test | Action::Userconfig if !orphan => {
                let command = format!("config {found} {} {name}", action.name());
                return self.intercept(call, &command, effects);
            }
            _ => {}
        }
        unknown(&id, &call.command)
    }

    fn remove_orphan(&mut self, id: &str, command: &str, effects: &mut Vec<Effect>) -> Step {
        // it may have waited for another command
        if !self.nodes.contains_key(id) || !self.is_orphan(id) {
            return unknown(id, command);
        }
        self.remove_saved(id, effects, |_, removed, _| {
            if removed {
                message(status::OK, "")
            } else {
                message(
                    status::SERVICE_UNAVAILABLE,
                    "could not safely remove the saved configuration",
                )
            }
        })
    }
}
