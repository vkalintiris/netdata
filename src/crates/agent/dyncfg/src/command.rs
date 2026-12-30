// SPDX-License-Identifier: GPL-3.0-or-later
//! The commands of users: `config tree` and `config <id> <command> [<name>]`.

use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use nd_functions::{Access, Invocation, Provider, Reply, Responder, status, validate_payload};
use nd_plugin_proto::dyncfg::{Cmds, ConfigType, SourceType, Status};
use nd_text::JsonWriter;
use nd_text::split::{Delimiters, split};
use uuid::Uuid;

use crate::daemon::{Request, message};
use crate::files::FileOp;
use crate::node::{
    ACCEPTED_DISABLED, Action, Current, Node, Owner, Phase, Restore, Saved, is_success,
    is_valid_id, now_ut, sanitize_cmds, status_of, template_of,
};
use crate::service::{DynCfg, Effect, State, lock};
use crate::tree;
use crate::writer::attempt;

const SERVICE_UNAVAILABLE: u16 = status::SERVICE_UNAVAILABLE;
const INTERNAL_ERROR: u16 = 500;
const BAD_REQUEST: u16 = status::BAD_REQUEST;
const UNPROCESSABLE: u16 = 422;
const CONTENT_TYPE: &str = "application/json";

/// The provider of the Function `config`, and of each `config <id>`.
pub(crate) struct Method {
    dyncfg: Weak<DynCfg>,
    owner: Option<Owner>,
    /// `config` itself, which gets what no `config <id>` takes.
    catch_all: bool,
}

impl Method {
    pub(crate) fn new(dyncfg: Weak<DynCfg>, owner: Option<Owner>, catch_all: bool) -> Self {
        Self {
            dyncfg,
            owner,
            catch_all,
        }
    }

    fn target(&self, transaction: Uuid) -> Option<Arc<dyn Provider>> {
        let dyncfg = self.dyncfg.upgrade()?;
        let in_flight = lock(&dyncfg.in_flight);
        in_flight.get(&transaction).cloned()
    }
}

impl Provider for Method {
    fn start(&self, call: Invocation, responder: Responder) {
        let Some(dyncfg) = self.dyncfg.upgrade() else {
            return;
        };
        let catch_all = self.catch_all;
        let runtime = dyncfg.runtime.clone();
        // files are written and the daemon's own handlers run on this path
        runtime.spawn_blocking(move || dyncfg.run(call, responder, catch_all));
    }

    fn cancel(&self, transaction: Uuid) {
        if let Some(provider) = self.target(transaction) {
            provider.cancel(transaction);
        }
    }

    fn progress(&self, transaction: Uuid) {
        if let Some(provider) = self.target(transaction) {
            provider.progress(transaction);
        }
    }

    fn is_available(&self) -> bool {
        self.owner.as_ref().is_none_or(Owner::is_available)
    }
}

/// The command of a call to the config API: `action` (`tree` when empty), and the `path`, `id` and `name`
/// parameters. The error is the answer to give.
pub fn api_command(action: &str, path: &str, id: &str, name: &str) -> Result<String, Reply> {
    if action.is_empty() || action == "tree" {
        let path = if path.is_empty() { "/" } else { path };
        let quoted = |text: &str| text.replace(['\'', '"'], "_");
        return Ok(format!("config tree '{}' '{}'", quoted(path), quoted(id)));
    }
    let refuse = |text: &str| Reply::error(BAD_REQUEST, text);
    if !is_valid_id(id) {
        return Err(refuse("Invalid id"));
    }
    let action = Action::from_name(action.as_bytes()).ok_or_else(|| refuse("Invalid action"))?;
    if !action.takes_name() {
        return Ok(format!("config {id} {}", action.name()));
    }
    let (mut id, mut name) = (id, name);
    if action == Action::Test && name.is_empty() {
        (id, name) = id.rsplit_once(':').unwrap_or((id, "test"));
    }
    if !is_valid_id(name) {
        return Err(refuse("Invalid name"));
    }
    Ok(format!("config {id} {} {name}", action.name()))
}

/// A user's command that the owner is asked to run, and what has to happen with its answer.
struct Pending {
    id: String,
    /// The job that an `add` makes.
    child: Option<String>,
    action: Action,
    name: Option<String>,
    command: String,
    source: String,
    payload: Option<Arc<[u8]>>,
    access: Access,
    transaction: Uuid,
    binding: u64,
    revision: u64,
    health: u64,
    restoring_disable: bool,
}

pub(crate) struct Forward {
    owner: Owner,
    /// The configuration of the owner that gets it.
    route: String,
    command: String,
    payload: Option<Arc<[u8]>>,
    pending: Pending,
}

pub(crate) enum Step {
    Answer(Reply),
    /// The tree, which still needs the agent.
    Tree(Box<JsonWriter>),
    Ask(Box<Forward>),
    /// The answer waits for the disk, which changes the file of this configuration.
    Write(String, FileOp, Then),
    /// It waits for a command that changes the file of this configuration.
    Later(String, Turn),
}

/// What follows a write, and the answer to give; `false` when the disk did not take it.
type Then = Box<dyn FnOnce(&mut State, bool, &mut Vec<Effect>) -> Reply + Send>;

/// The step of a command that had to wait for another.
pub(crate) type Turn = Box<dyn FnOnce(&mut State, &mut Vec<Effect>) -> Step + Send>;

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

fn words(command: &str) -> Vec<String> {
    let mut line = command.as_bytes().to_vec();
    split(&mut line, Delimiters::Whitespace, 20)
        .into_iter()
        .map(|w| String::from_utf8_lossy(w).into_owned())
        .collect()
}

fn max_words(action: Option<Action>) -> usize {
    if action.is_some_and(Action::takes_name) {
        4
    } else {
        3
    }
}

fn may(access: Access, required: Access) -> bool {
    access.0 & required.0 == required.0
}

fn answer(code: u16, text: &str) -> Step {
    Step::Answer(message(code, text))
}

fn unknown(id: &str, command: &str) -> Step {
    tracing::warn!(
        "DYNCFG: unknown config id '{id}' in call: '{command}'. This can happen if the plugin that registered the \
         dynamic configuration is not running now."
    );
    Step::Answer(Reply::error(status::NOT_FOUND, "Unknown config id given."))
}

const NOT_FOUND_TEXT: &str = "dyncfg functions intercept: id is not found";

impl State {
    /// The template that `id` would be a new job of.
    fn template_of_new_job(&self, id: &str) -> Option<&str> {
        let template = template_of(id)?;
        let node = self.nodes.get_key_value(template)?;
        (node.1.kind == ConfigType::Template).then_some(node.0.as_str())
    }

    /// Not offered by anyone now.
    pub(crate) fn is_orphan(&mut self, id: &str) -> bool {
        !self.is_busy(id)
            && !self.waits_for_template(id)
            && !self.nodes.get(id).is_some_and(Node::is_available)
    }

    /// `config <id> <command> [<name>]`.
    fn intercept(&mut self, call: &Invocation, command: &str, effects: &mut Vec<Effect>) -> Step {
        let words = words(command);
        let get = |i: usize| words.get(i).map_or("", String::as_str);
        let (mut id, verb, mut name) = (get(1), get(2), get(3));
        if get(0) != "config" || id.is_empty() || words.len() < 3 {
            return answer(
                BAD_REQUEST,
                "dyncfg functions intercept: this is not a dyncfg request",
            );
        }
        let Some(action) = Action::from_name(verb.as_bytes()) else {
            return answer(
                BAD_REQUEST,
                "dyncfg functions intercept: invalid command received",
            );
        };
        if words.len() > max_words(Some(action)) {
            return answer(
                BAD_REQUEST,
                "dyncfg functions intercept: unexpected words after the command",
            );
        }
        if action.takes_name() {
            if action == Action::Test && name.is_empty() {
                (id, name) = id.rsplit_once(':').unwrap_or((id, "test"));
            }
            if name.is_empty() {
                return answer(
                    BAD_REQUEST,
                    "dyncfg functions intercept: this action requires a name",
                );
            }
        }
        match (action.takes_payload(), call.payload.is_some()) {
            (true, false) => {
                return answer(
                    BAD_REQUEST,
                    "dyncfg functions intercept: this action requires a payload",
                );
            }
            (false, true) => {
                return answer(
                    BAD_REQUEST,
                    "dyncfg functions intercept: this action does not require a payload",
                );
            }
            _ => {}
        }
        let child = if action == Action::Add {
            if name.contains(':') || !is_valid_id(name) {
                return answer(BAD_REQUEST, "invalid job name");
            }
            Some(format!("{id}:{name}"))
        } else {
            None
        };

        let found = if self.nodes.contains_key(id) {
            Some(id)
        } else if matches!(action, Action::Test | Action::Userconfig) {
            self.template_of_new_job(id)
        } else {
            None
        };
        let Some(node_id) = found.map(str::to_string) else {
            return answer(status::NOT_FOUND, NOT_FOUND_TEXT);
        };
        let Some(node) = self.nodes.get(&node_id) else {
            return answer(status::NOT_FOUND, NOT_FOUND_TEXT);
        };

        if let Some(child) = &child
            && let Some(job) = self.nodes.get(child)
            && (!job.restore.hidden
                || job.restore.parent != node.restore.binding
                || job.restore.stock_add != 0
                || job.saved.saves != 0
                || self.files.is_present(child))
        {
            return answer(
                BAD_REQUEST,
                "dyncfg functions intercept: a configuration with this name already exists",
            );
        }

        // a job that the plugin has not announced yet is reached through its template
        let mut route_id = node_id.clone();
        if node.restore.via_template
            && !node.restore.published
            && let Some(template) = template_of(&node_id)
            && let Some(parent) = self.parent_of(&node_id)
            && parent.restore.published
            && node.restore.parent == parent.restore.binding
        {
            route_id = template.to_string();
        }
        let Some(route) = self.nodes.get(&route_id) else {
            return answer(status::NOT_FOUND, NOT_FOUND_TEXT);
        };

        let view = matches!(action, Action::Get | Action::Schema | Action::Userconfig);
        if view && !may(call.access, route.view_access) {
            return answer(
                status::FORBIDDEN,
                "dyncfg: you don't have enough view permissions to execute this command",
            );
        }
        if !view && !may(call.access, route.edit_access) {
            return answer(
                status::FORBIDDEN,
                "dyncfg: you don't have enough edit permissions to execute this command",
            );
        }

        let kind = node.kind;
        if !node.cmds.contains(action.cmd()) {
            return answer(
                BAD_REQUEST,
                "dyncfg functions intercept: this command is not supported by this configuration node",
            );
        }
        if action == Action::Add && kind != ConfigType::Template {
            return answer(
                BAD_REQUEST,
                "dyncfg functions intercept: add command is only allowed in templates",
            );
        }
        if action == Action::Enable
            && kind == ConfigType::Job
            && self
                .parent_of(&node_id)
                .is_some_and(|p| p.saved.user_disabled)
        {
            return answer(
                BAD_REQUEST,
                "dyncfg functions intercept: this job belongs to disabled template",
            );
        }

        let restoring_disable =
            match self.check_registration(&node_id, &route_id, child.as_deref(), action, effects) {
                Ok(restoring) => restoring,
                Err(reason) => return answer(SERVICE_UNAVAILABLE, reason),
            };

        if kind == ConfigType::Template
            && matches!(action, Action::Enable | Action::Disable | Action::Restart)
        {
            return self.on_template(call, command, &node_id, action, effects);
        }
        if action == Action::Schema {
            let of = match kind {
                ConfigType::Job => template_of(&node_id),
                _ => Some(node_id.as_str()),
            };
            if let Some(schema) = of.and_then(|of| self.schema_of(of)) {
                return Step::Answer(schema);
            }
        }
        let waiting = self.waits_for_template(&node_id);
        let owner = self.nodes.get(&route_id).and_then(|r| r.owner.clone());
        let Some(owner) = owner.filter(|_| !waiting) else {
            return answer(
                SERVICE_UNAVAILABLE,
                "configuration is not registered yet, retry the command",
            );
        };

        let deadline = self.now() + Duration::from_secs(call.timeout_s.max(0) as u64);
        let mut sent = command.to_string();
        let mut payload = call.payload.clone();
        let Some(node) = self.nodes.get(&node_id) else {
            return answer(status::NOT_FOUND, NOT_FOUND_TEXT);
        };
        let phase = node.restore.phase;
        let mut revision = 0;
        if phase != Phase::Legacy {
            if restoring_disable {
                if let Some(restore) = self.pending_disable(&node_id) {
                    sent = restore.command;
                    payload = restore.payload;
                }
                revision = self.nodes.get(&node_id).map_or(0, |n| n.restore.revision);
            } else {
                revision = self.next();
                let generation = self
                    .nodes
                    .get(&node_id)
                    .map_or("", |n| n.restore.generation.as_str());
                sent = format!("{command} restore-v1 {generation} {revision}");
            }
            if let Some(child) = &child {
                if !self.reserve_add(&node_id, child, &call.source, revision, deadline) {
                    return answer(SERVICE_UNAVAILABLE, "could not reserve job");
                }
            } else if action.is_mutation()
                && let Some(node) = self.nodes.get_mut(&node_id)
            {
                node.restore.revision = revision;
                node.restore.mutation = Some(action);
                node.restore.edit_revision = revision;
                node.restore.edit_deadline = Some(deadline);
            }
        }
        let Some(node) = self.nodes.get(&node_id) else {
            return answer(status::NOT_FOUND, NOT_FOUND_TEXT);
        };

        Step::Ask(Box::new(Forward {
            owner,
            route: route_id,
            command: sent,
            payload,
            pending: Pending {
                child,
                action,
                name: (!name.is_empty()).then(|| name.to_string()),
                command: command.to_string(),
                source: call.source.clone(),
                payload: call.payload.clone(),
                access: call.access,
                transaction: call.transaction,
                binding: node.restore.binding,
                revision,
                health: node.restore.health,
                restoring_disable,
                id: node_id,
            },
        }))
    }

    /// Whether the state of the registration and of the files allows the command. `Ok(true)`: a Disable that has
    /// to carry the settings of a job that has not taken them yet.
    fn check_registration(
        &mut self,
        id: &str,
        route: &str,
        child: Option<&str>,
        action: Action,
        effects: &mut Vec<Effect>,
    ) -> Result<bool, &'static str> {
        const CHANGED: &str = "registration changed";
        let Some(node) = self.nodes.get(id) else {
            return Err(CHANGED);
        };
        let r = &node.restore;
        if r.phase == Phase::Legacy {
            const REPAIR: &str =
                "repair the saved configuration and restart the Agent before retrying";
            // nobody is asked to make a job that cannot be saved
            if action == Action::Add && child.is_some_and(|c| self.files.is_unsafe(c)) {
                return Err(REPAIR);
            }
            // the daemon's handlers apply an edit before it is saved: refuse what cannot be saved
            if !self.nodes.get(route).is_some_and(|n| n.sync) {
                return Ok(false);
            }
            let flags = matches!(action, Action::Enable | Action::Disable);
            if flags && node.saved.user_disabled == (action == Action::Disable)
                || !flags && !matches!(action, Action::Add | Action::Update | Action::Remove)
            {
                return Ok(false);
            }
            let damaged = flags && node.saved.invalid_payload;
            if self.files.is_unsafe(child.unwrap_or(id))
                || damaged && !node.cmds.contains(Cmds::UPDATE)
            {
                return Err(REPAIR);
            }
            if damaged {
                return Err("update the damaged configuration before changing its enabled state");
            }
            return Ok(false);
        }

        let template = template_of(id);
        let parent = self.parent_of(id).map(|p| p.restore.binding);
        if r.hidden || !r.published && route == id || r.parent != 0 && parent != Some(r.parent) {
            return Err(CHANGED);
        }
        if !action.is_mutation() {
            return Ok(false);
        }
        // Disable stops a correction that runs but could not be saved
        let phase = r.phase;
        let stop_live = action == Action::Disable && phase == Phase::Adopted;
        if self.files.is_unsafe(id)
            || child.is_some_and(|c| self.files.is_unsafe(c))
            || parent.is_some() && template.is_some_and(|t| self.files.is_unsafe(t))
            || node.saved.invalid_payload
                && !stop_live
                && !matches!(action, Action::Remove | Action::Update)
        {
            return Err("repair the saved configuration before changing this job");
        }
        if self.is_busy(id) {
            let Some(node) = self.nodes.get_mut(id) else {
                return Err(CHANGED);
            };
            let r = &mut node.restore;
            if action == Action::Disable && r.edit_deadline.is_none() && r.phase != Phase::Adding {
                let restoring = r.phase != Phase::Adopted && !r.policy_pending;
                r.policy_pending = false;
                r.deadline = None;
                return Ok(restoring);
            }
            if r.policy_pending && r.deadline.is_none() && parent.is_some() {
                effects.extend(self.apply_policy(id, Action::Enable));
            } else if r.phase == Phase::Uncertain {
                effects.extend(self.restore_begin(id, true));
            }
            return Err("job configuration is pending, retry the command");
        }
        if phase == Phase::Blocked && matches!(action, Action::Enable | Action::Restart) {
            return Err("replace or remove the rejected configuration first");
        }
        Ok(false)
    }

    /// Enable, Disable and Restart of a template are applied to its jobs by the daemon.
    fn on_template(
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
            return answer(status::NOT_FOUND, NOT_FOUND_TEXT);
        };
        if node.saved.user_disabled == disabled {
            return Step::Answer(self.apply_template(&request, effects));
        }
        let before = node.saved.clone();
        node.saved.user_disabled = disabled;
        let new = !self.files.is_present(&id);
        let op = self.files.save(&id, node);
        let policy = std::mem::replace(&mut node.saved, before);
        let failed = || message(INTERNAL_ERROR, "could not save template policy");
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
            return message(status::NOT_FOUND, NOT_FOUND_TEXT);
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
        if node.restore.binding != 0 {
            return self.restore_children(template, Some(action), effects);
        }
        let jobs: Vec<(String, bool)> = self
            .nodes
            .iter()
            .filter(|(job, n)| n.kind == ConfigType::Job && template_of(job) == Some(template))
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

    /// Runs `turn` now, or after the commands that change the file of `id`. So a file has only what was saved before
    /// it, and what a failed write takes back is not the change of another command.
    fn in_turn(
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
    fn next_turn(&mut self, id: &str) -> Option<(Turn, Responder)> {
        let next = self.writing.get_mut(id)?.pop_front();
        if next.is_none() {
            self.writing.remove(id);
        }
        next
    }

    /// Changes what `id` has saved, at once, so that an owner that registers it meanwhile gets the new settings, and
    /// writes it. The change is taken back when the disk does not take it.
    fn store(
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
    fn not_stored(&mut self, id: &str, new: bool) {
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
    fn remove_saved(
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

    /// Keeps a new job under the daemon's control until the plugin has validated it.
    fn reserve_add(
        &mut self,
        template: &str,
        child: &str,
        source: &str,
        revision: u64,
        deadline: Instant,
    ) -> bool {
        if let Some(job) = self.nodes.get_mut(child) {
            job.restore.stock_add = revision;
            job.restore.edit_deadline = Some(deadline);
            return true;
        }
        if !self.create_job(template, child, source) {
            return false;
        }
        let binding = self.nodes.get(template).map_or(0, |n| n.restore.binding);
        self.begin_add(child, binding, revision, Some(deadline));
        true
    }

    /// The node of a job that a user added, before its plugin registers it.
    fn create_job(&mut self, template: &str, id: &str, source: &str) -> bool {
        let Some(parent) = self.nodes.get(template) else {
            return false;
        };
        let added = Cmds::GET.0
            | Cmds::UPDATE.0
            | Cmds::TEST.0
            | Cmds::ENABLE.0
            | Cmds::DISABLE.0
            | Cmds::REMOVE.0;
        let now = now_ut();
        let node = Node {
            serial: 0,
            host: parent.host,
            path: parent.path.clone(),
            cmds: Cmds(parent.cmds.0 & !Cmds::ADD.0 | added),
            kind: ConfigType::Job,
            view_access: parent.view_access,
            edit_access: parent.edit_access,
            current: Current {
                status: Status::Accepted,
                source_type: SourceType::Dyncfg,
                source: source.to_string(),
                created_ut: now,
                modified_ut: now,
            },
            saved: Saved::default(),
            restart_required: false,
            plugin_rejected: false,
            sync: parent.sync,
            listed: false,
            owner: parent.owner.clone(),
            registrations: 0,
            replays: 0,
            reports: 0,
            let_go: false,
            restore: Restore::default(),
        };
        self.merge(id, node, false);
        true
    }

    /// The schema file of a configuration, as an answer.
    fn schema_of(&self, id: &str) -> Option<Reply> {
        self.schema_dirs.find(id).map(|body| {
            let mut reply = Reply::json(status::OK, body);
            reply.expires = (now_ut() / 1_000_000) as i64;
            reply
        })
    }

    /// `config ...` that no `config <id>` takes.
    fn catch_all(&mut self, call: &Invocation, effects: &mut Vec<Effect>) -> Step {
        let words = words(&call.command);
        let get = |i: usize| words.get(i).map_or("", String::as_str);
        if get(0) != "config" || get(1).is_empty() {
            return answer(BAD_REQUEST, "invalid function call, expected: config tree");
        }
        if get(1) == "tree" {
            let path = if get(2).is_empty() { "/" } else { get(2) };
            let id = Some(get(3)).filter(|id| !id.is_empty());
            if id.is_some_and(|id| !is_valid_id(id)) {
                return answer(BAD_REQUEST, "invalid id given");
            }
            return Step::Tree(Box::new(self.tree(path, id, call.access)));
        }

        let (id, verb, mut name) = (get(1), get(2), get(3).to_string());
        let action = Action::from_name(verb.as_bytes());
        if words.len() > max_words(action) {
            return answer(BAD_REQUEST, "unexpected words after the command");
        }
        let mut found = self.nodes.contains_key(id).then(|| id.to_string());
        if found.is_none()
            && let Some(template) = self.template_of_new_job(id)
        {
            if name.is_empty() {
                name = id.get(template.len() + 1..).unwrap_or_default().to_string();
            }
            found = Some(template.to_string());
        }

        if let Some(found) = found {
            let orphan = self.is_orphan(&found);
            let unannounced = self
                .nodes
                .get(&found)
                .is_some_and(|n| n.restore.via_template && !n.restore.published);
            match action {
                Some(Action::Enable | Action::Disable | Action::Restart)
                    if !orphan && unannounced =>
                {
                    return self.intercept(call, &call.command.clone(), effects);
                }
                Some(Action::Remove) if orphan && found == id => {
                    let allowed = self
                        .nodes
                        .get(id)
                        .is_some_and(|n| may(call.access, n.edit_access));
                    if !allowed {
                        return answer(
                            status::FORBIDDEN,
                            "dyncfg: you don't have enough edit permissions to execute this command",
                        );
                    }
                    let (id, command) = (id.to_string(), call.command.clone());
                    return self.in_turn(&id.clone(), effects, move |state, effects| {
                        state.remove_orphan(&id, &command, effects)
                    });
                }
                Some(action @ (Action::Get | Action::Test | Action::Userconfig)) if !orphan => {
                    let mut command = format!("config {found} {}", action.name());
                    if action != Action::Get {
                        command.push(' ');
                        command.push_str(&name);
                    }
                    return self.intercept(call, &command, effects);
                }
                _ => {}
            }
        }
        unknown(id, &call.command)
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
                    SERVICE_UNAVAILABLE,
                    "could not safely remove the saved configuration",
                )
            }
        })
    }

    /// Stores what the owner accepted as the user's settings of `id`.
    fn save_change(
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
            if pending.binding != 0
                && pending.child.is_none()
                && node.restore.health != pending.health
            {
                node.current.status = latest;
            }
        };
        self.store(id, change, effects, then)
    }

    /// The node of a job that an accepted Add made, while it is still the one of that command.
    fn added_job(&mut self, id: &str, parent: u64, revision: u64) -> Option<&mut Node> {
        self.nodes
            .get_mut(id)
            .filter(|j| j.restore.parent == parent && j.restore.revision == revision)
    }

    fn complete_add(&mut self, reply: Reply, pending: Pending, effects: &mut Vec<Effect>) -> Step {
        let Some(child) = pending.child.clone() else {
            return Step::Answer(reply);
        };
        let child = child.as_str();
        let code = reply.status;
        if pending.binding != 0 {
            if let Some(job) = self.nodes.get_mut(child)
                && job.restore.stock_add == pending.revision
            {
                if !is_success(code) {
                    job.restore.stock_add = 0;
                    job.restore.edit_deadline = None;
                    return Step::Answer(reply);
                }
                let deadline = job.restore.edit_deadline;
                self.begin_add(child, pending.binding, pending.revision, deadline);
            }
            let Some(job) = self.added_job(child, pending.binding, pending.revision) else {
                return answer(SERVICE_UNAVAILABLE, "job registration changed");
            };
            if !is_success(code) {
                if job.restore.published {
                    job.current.status = Status::Incomplete;
                } else {
                    self.discard(child);
                }
                return Step::Answer(reply);
            }
        } else if !is_success(code) {
            return Step::Answer(reply);
        } else if !self.create_job(&pending.id, child, &pending.source) {
            return answer(SERVICE_UNAVAILABLE, "job unavailable");
        }

        let of = child.to_string();
        let kind = self
            .nodes
            .get(&pending.id)
            .map_or_else(Default::default, |n| n.kind);
        let (binding, revision) = (pending.binding, pending.revision);
        let request = Logged::of(kind, &pending);
        let reports = self.nodes.get(child).map(|n| n.reports);
        self.save_change(
            child,
            code,
            &pending,
            effects,
            move |state, stored, effects| {
                if !stored {
                    if let Some(job) = state.nodes.get_mut(&of)
                        && Some(job.reports) == reports
                    {
                        job.current.status = Status::Incomplete;
                    }
                    return message(INTERNAL_ERROR, "could not save the new job");
                }
                // not when the template was registered again: then the job is restored as any saved one
                if binding != 0
                    && let Some(job) = state.added_job(&of, binding, revision)
                {
                    job.restore.add_saved = true;
                    if job.restore.published {
                        effects.extend(state.restore_begin(&of, false));
                    }
                }
                request.log(&reply);
                reply
            },
        )
    }

    /// The owner answered a command that changes something.
    fn complete(&mut self, pending: Pending, mut reply: Reply, effects: &mut Vec<Effect>) -> Step {
        let changed = || answer(SERVICE_UNAVAILABLE, "registration changed");
        let id = pending.id.clone();
        let id = id.as_str();
        let parent = self.parent_of(id).map(|p| p.restore.binding);
        let Some(node) = self.nodes.get_mut(id) else {
            return changed();
        };
        let r = &mut node.restore;
        if r.binding != pending.binding
            || r.parent != 0 && parent != Some(r.parent)
            || pending.binding != 0
                && pending.child.is_none()
                && pending.revision != r.edit_revision
        {
            return changed();
        }
        let (kind, action) = (node.kind, pending.action);

        if action == Action::Add {
            return self.complete_add(reply, pending, effects);
        }

        if pending.restoring_disable {
            let r = &mut node.restore;
            if reply.status == ACCEPTED_DISABLED || reply.status == UNPROCESSABLE {
                r.disable_requested = false;
                if pending.revision == r.revision {
                    let rejected = reply.status == UNPROCESSABLE;
                    r.deadline = None;
                    node.plugin_rejected = rejected;
                    r.phase = if rejected {
                        Phase::Blocked
                    } else {
                        Phase::Adopted
                    };
                    if r.health == pending.health {
                        node.current.status = if rejected {
                            Status::Failed
                        } else {
                            Status::Disabled
                        };
                    }
                }
                reply = message(status::OK, "disabled");
            } else {
                if pending.revision == r.revision {
                    r.phase = Phase::Uncertain;
                }
                reply = message(SERVICE_UNAVAILABLE, "disable not confirmed");
            }
        }

        let logged = Logged::of(kind, &pending);
        let done = Done {
            logged,
            binding: pending.binding,
            revision: pending.revision,
            parent,
        };
        if !is_success(reply.status) {
            return Step::Answer(self.completed(&done, reply, false, effects));
        }
        let Some(node) = self.nodes.get_mut(id) else {
            return changed();
        };
        let failed = || message(INTERNAL_ERROR, "could not save configuration");
        match action {
            Action::Update => {
                let code = reply.status;
                let corrected = done.binding != 0 && node.restore.phase != Phase::Adopted;
                if done.binding != 0 {
                    node.restore.phase = Phase::Adopted;
                }
                self.save_change(
                    id,
                    code,
                    &pending,
                    effects,
                    move |state, stored, effects| {
                        let reply = if stored { reply } else { failed() };
                        state.completed(&done, reply, corrected, effects)
                    },
                )
            }
            Action::Enable | Action::Disable => {
                node.restore.disable_requested = false;
                let disabled = action == Action::Disable;
                if node.saved.user_disabled == disabled {
                    return Step::Answer(self.completed(&done, reply, false, effects));
                }
                self.store(
                    id,
                    |node| node.saved.user_disabled = disabled,
                    effects,
                    move |state, stored, effects| {
                        let reply = if stored { reply } else { failed() };
                        state.completed(&done, reply, false, effects)
                    },
                )
            }
            Action::Remove => self.remove_saved(id, effects, move |state, removed, effects| {
                if removed {
                    done.logged.log(&reply);
                    return reply;
                }
                let refused = message(INTERNAL_ERROR, "could not remove saved configuration");
                state.completed(&done, refused, false, effects)
            }),
            _ => Step::Answer(self.completed(&done, reply, false, effects)),
        }
    }

    /// What ends a command that changes something, after what it saved is on the disk.
    fn completed(
        &mut self,
        done: &Done,
        reply: Reply,
        corrected: bool,
        effects: &mut Vec<Effect>,
    ) -> Reply {
        done.logged.log(&reply);
        let (id, action) = (done.logged.id.as_str(), done.logged.action);
        if done.binding != 0
            && let Some(node) = self.nodes.get_mut(id)
            && node.restore.binding == done.binding
        {
            let r = &mut node.restore;
            // not what a later command has set while this one waited for the disk
            if r.edit_revision <= done.revision {
                r.mutation = None;
                r.edit_revision = 0;
                r.edit_deadline = None;
            }
            let toggled = matches!(action, Action::Enable | Action::Disable);
            // the template's policy changed while the command was on its way
            if done.parent.is_some()
                && r.revision != done.revision
                && (corrected || toggled || r.policy_pending)
            {
                effects.extend(self.apply_policy(id, Action::Enable));
            }
        }
        reply
    }
}

impl DynCfg {
    pub(crate) fn run(self: Arc<Self>, call: Invocation, responder: Responder, catch_all: bool) {
        if call.cancelled.is_cancelled() {
            responder.respond(Reply::error(
                status::CLIENT_CLOSED_REQUEST,
                "Request cancelled",
            ));
            return;
        }
        let step = self.settle(responder, |state, effects| {
            if catch_all {
                state.catch_all(&call, effects)
            } else {
                state.intercept(&call, &call.command, effects)
            }
        });
        let Some((step, responder)) = step else {
            return;
        };

        let forward = match step {
            Step::Answer(reply) => return responder.respond(reply),
            Step::Tree(json) => return responder.respond(tree::reply(*json, &self.agent())),
            Step::Ask(forward) => *forward,
            // `settle` has taken it
            Step::Write(..) | Step::Later(..) => return,
        };
        let pending = forward.pending;
        let provider = match forward.owner {
            Owner::Daemon(handler) => {
                let reply = handler.handle(&Request {
                    id: &forward.route,
                    action: pending.action,
                    name: pending.name.as_deref(),
                    payload: forward.payload.as_deref(),
                    access: pending.access,
                    source: &pending.source,
                    saved: false,
                });
                return self.finish(pending, reply, responder);
            }
            Owner::Plugin(provider) => provider,
        };
        if provider.needs_valid_payload()
            && let Some(payload) = &forward.payload
            && let Err(reason) = validate_payload(payload)
        {
            let reply = Reply::error(BAD_REQUEST, &reason);
            return self.finish(pending, reply, responder);
        }
        let transaction = call.transaction;
        lock(&self.in_flight).insert(transaction, provider.clone());
        let dyncfg = self.clone();
        let inner = responder.intercept(move |reply, responder| {
            let reply = reply.unwrap_or_else(|| {
                Reply::error(
                    SERVICE_UNAVAILABLE,
                    "The plugin that was servicing this request, exited before responding.",
                )
            });
            lock(&dyncfg.in_flight).remove(&transaction);
            dyncfg.finish(pending, reply, responder);
        });
        let cancelled = call.cancelled.clone();
        provider.start(
            Invocation {
                command: forward.command,
                payload: forward.payload,
                ..call
            },
            inner,
        );
        // the caller may have given up before there was anyone to tell
        if cancelled.is_cancelled() {
            provider.cancel(transaction);
        }
    }

    /// Runs on the task that has the answer of the owner, so that answers take effect in their order.
    fn finish(self: &Arc<Self>, pending: Pending, reply: Reply, responder: Responder) {
        if !pending.action.is_mutation() {
            return responder.respond(reply);
        }
        let step = self.settle(responder, |state, effects| {
            let saves = is_success(reply.status) && pending.action != Action::Restart;
            let id = pending.child.as_ref().unwrap_or(&pending.id).clone();
            if !saves || !state.writing.contains_key(&id) {
                return state.complete(pending, reply, effects);
            }
            let owner = state.nodes.get(&pending.id).and_then(|n| n.owner.clone());
            let replays = state.nodes.get(&id).map(|n| n.replays);
            state.in_turn(&id.clone(), effects, move |state, effects| {
                // the plugin that took its place has what was saved before this
                let now = state.nodes.get(&pending.id).and_then(|n| n.owner.as_ref());
                if owner.is_some_and(|o| o.is_replaced_by(now)) {
                    return answer(SERVICE_UNAVAILABLE, "registration changed");
                }
                // so has the same plugin, if that was repeated to it since
                let again = pending.action != Action::Remove
                    && state.nodes.get(&id).map(|n| n.replays) != replays;
                let step = state.complete(pending, reply, effects);
                if again {
                    state.offer_again(&id, effects);
                }
                step
            })
        });
        if let Some((Step::Answer(reply), responder)) = step {
            responder.respond(reply);
        }
    }

    /// Takes a step under the lock. One that writes goes to the writer there, which keeps the order of the writes,
    /// and is answered from there; any other comes back.
    fn settle(
        self: &Arc<Self>,
        responder: Responder,
        step: impl FnOnce(&mut State, &mut Vec<Effect>) -> Step,
    ) -> Option<(Step, Responder)> {
        self.locked(|state, effects| match step(state, effects) {
            Step::Write(id, op, then) => {
                state.writing.entry(id.clone()).or_default();
                let dyncfg = self.clone();
                state.writer.submit(op, move |stored| {
                    dyncfg.written(&id, stored, then, responder);
                });
                None
            }
            Step::Later(id, turn) => {
                let waiting = state.writing.entry(id).or_default();
                waiting.push_back((turn, responder));
                None
            }
            other => Some((other, responder)),
        })
    }

    /// Answers the command whose file was written, then goes on with those that wait for it, until one writes.
    fn written(self: &Arc<Self>, id: &str, stored: bool, then: Then, responder: Responder) {
        attempt(|| {
            let reply = self.locked(|state, effects| then(state, stored, effects));
            responder.respond(reply);
        });
        while let Some((turn, responder)) = self.update(|state| state.next_turn(id)) {
            match attempt(|| self.settle(responder, turn)) {
                // its own write goes on with the others
                Some(None) => return,
                Some(Some((Step::Answer(reply), responder))) => responder.respond(reply),
                _ => {}
            }
        }
    }
}

/// A command on a template, for when its policy is saved.
struct TemplateRequest {
    id: String,
    action: Action,
    command: String,
    source: String,
    transaction: Uuid,
}

/// What the log says about a command of a user that succeeded.
struct Logged {
    kind: ConfigType,
    id: String,
    action: Action,
    name: Option<String>,
    command: String,
    source: String,
    transaction: Uuid,
}

impl Logged {
    fn of(kind: ConfigType, pending: &Pending) -> Self {
        Self {
            kind,
            id: pending.id.clone(),
            action: pending.action,
            name: pending.name.clone(),
            command: pending.command.clone(),
            source: pending.source.clone(),
            transaction: pending.transaction,
        }
    }

    fn log(&self, reply: &Reply) {
        if is_success(reply.status) {
            log_user_action(
                self.kind,
                &self.id,
                self.action,
                self.name.as_deref(),
                &self.command,
                &self.source,
                self.transaction,
            );
        }
    }
}

/// What [`State::completed`] needs of the command.
struct Done {
    logged: Logged,
    binding: u64,
    revision: u64,
    parent: Option<u64>,
}

fn log_user_action(
    kind: ConfigType,
    id: &str,
    action: Action,
    name: Option<&str>,
    request: &str,
    source: &str,
    transaction: Uuid,
) {
    // `method=...,role=...,permissions=...,user=...,account=...,ip=...,forwarded_for=...`
    let field = |key: &str| {
        source
            .split(',')
            .filter_map(|part| part.split_once('='))
            .find_map(|(k, v)| (k == key).then_some(v))
            .unwrap_or("")
    };
    let kind = match kind {
        ConfigType::Single => "on",
        ConfigType::Template => "on template",
        ConfigType::Job => "on job",
    };
    let name = name.map_or_else(String::new, |n| format!("{n} "));
    let who = match field("user") {
        "" => format!("from source: {source}"),
        user => format!("by user '{user}', IP '{}'", field("ip")),
    };
    tracing::info!(
        // what C logs it at
        priority = "notice",
        module = "DYNCFG",
        msg_id = nd_log::msgid::DYNCFG_USER_ACTION,
        request,
        transaction = %transaction.simple(),
        account = field("account"),
        user = field("user"),
        role = field("role"),
        permissions = field("permissions"),
        src_ip = field("ip"),
        src_forwarded_for = field("forwarded_for"),
        "DYNCFG USER ACTION '{}' {name}{kind} '{id}' {who}",
        action.name()
    );
}
