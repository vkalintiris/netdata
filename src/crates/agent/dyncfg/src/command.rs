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

struct Forward {
    owner: Owner,
    /// The configuration of the owner that gets it.
    route: String,
    command: String,
    payload: Option<Arc<[u8]>>,
    pending: Pending,
}

enum Step {
    Answer(Reply),
    /// The tree, which still needs the agent.
    Tree(Box<JsonWriter>),
    Ask(Box<Forward>),
    /// The answer waits for the disk.
    Write(FileOp, Then),
}

/// What follows a write, and the answer to give; `false` when the disk did not take it.
pub(crate) type Then = Box<dyn FnOnce(&mut State, bool, &mut Vec<Effect>) -> Reply + Send>;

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

        let deadline = Instant::now() + Duration::from_secs(call.timeout_s.max(0) as u64);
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
        let Some(node) = self.nodes.get_mut(id) else {
            return answer(status::NOT_FOUND, NOT_FOUND_TEXT);
        };
        let (was, cmds) = (node.saved.clone(), node.cmds);
        match action {
            Action::Enable => node.saved.user_disabled = false,
            Action::Disable => node.saved.user_disabled = true,
            _ => {}
        }
        let changed = node.saved.user_disabled != was.user_disabled;
        let request = TemplateRequest {
            id: id.to_string(),
            action,
            command: command.to_string(),
            source: call.source.clone(),
            transaction: call.transaction,
        };
        if !changed {
            return Step::Answer(self.apply_template(&request, effects));
        }
        self.store(id, was, cmds, effects, move |state, stored, effects| {
            if stored {
                state.apply_template(&request, effects)
            } else {
                message(INTERNAL_ERROR, "could not save template policy")
            }
        })
    }

    /// What is saved as the policy of a template, applied to its jobs.
    fn apply_template(&mut self, request: &TemplateRequest, effects: &mut Vec<Effect>) -> Reply {
        let (id, action) = (request.id.as_str(), request.action);
        let Some(node) = self.nodes.get(id) else {
            return message(status::NOT_FOUND, NOT_FOUND_TEXT);
        };
        let binding = node.restore.binding;
        log_user_action(
            node.kind,
            id,
            action,
            None,
            &request.command,
            &request.source,
            request.transaction,
        );

        if binding != 0 {
            self.restore_children(id, Some(action), effects);
        } else {
            let jobs: Vec<(String, bool)> = self
                .nodes
                .iter()
                .filter(|(job, n)| n.kind == ConfigType::Job && template_of(job) == Some(id))
                .map(|(job, n)| (job.clone(), n.saved.user_disabled))
                .collect();
            for (job, disabled) in jobs {
                let action = match action {
                    Action::Enable if disabled => Action::Disable,
                    other => other,
                };
                effects.extend(self.replay(&job, action));
            }
        }
        message(status::OK, "applied to all template job")
    }

    /// Writes what `id` has saved now. `before` and `cmds` come back when the disk does not take it and nothing was
    /// saved after it.
    fn store(
        &mut self,
        id: &str,
        before: Saved,
        cmds: Cmds,
        effects: &mut Vec<Effect>,
        then: impl FnOnce(&mut State, bool, &mut Vec<Effect>) -> Reply + Send + 'static,
    ) -> Step {
        let new = !self.files.is_present(id);
        let op = self
            .nodes
            .get_mut(id)
            .and_then(|node| self.files.save(id, node));
        let Some(op) = op else {
            if let Some(node) = self.nodes.get_mut(id) {
                (node.saved, node.cmds) = (before, cmds);
            }
            return Step::Answer(then(self, false, effects));
        };
        let (saves, marks) = (self.saves_of(id), self.marks(id));
        let id = id.to_string();
        Step::Write(
            op,
            Box::new(move |state, stored, effects| {
                if !stored && state.saves_of(&id) == saves {
                    if new {
                        state.files.forget(&id);
                    }
                    // commands that the owner declared meanwhile stay
                    let silent = state.marks(&id) == marks;
                    if let Some(node) = state.nodes.get_mut(&id) {
                        node.saved = before;
                        if silent {
                            node.cmds = cmds;
                        }
                    }
                }
                then(state, stored, effects)
            }),
        )
    }

    fn saves_of(&self, id: &str) -> u32 {
        self.nodes.get(id).map_or(0, |n| n.saved.saves)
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
                    let Some(op) = self.files.delete(id) else {
                        return answer(
                            SERVICE_UNAVAILABLE,
                            "could not safely remove the saved configuration",
                        );
                    };
                    let (id, saves) = (id.to_string(), self.saves_of(id));
                    return Step::Write(
                        op,
                        Box::new(move |state, removed, _| {
                            if !removed {
                                return message(
                                    SERVICE_UNAVAILABLE,
                                    "could not safely remove the saved configuration",
                                );
                            }
                            // saved again, or offered again, while the file was removed
                            if state.saves_of(&id) == saves {
                                state.files.forget(&id);
                                if state.is_orphan(&id) {
                                    state.unlist(&id);
                                    state.discard(&id);
                                }
                            }
                            message(status::OK, "")
                        }),
                    );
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
        tracing::warn!(
            "DYNCFG: unknown config id '{id}' in call: '{}'. This can happen if the plugin that registered the \
             dynamic configuration is not running now.",
            call.command
        );
        Step::Answer(Reply::error(status::NOT_FOUND, "Unknown config id given."))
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
        let Some(node) = self.nodes.get_mut(id) else {
            return Step::Answer(then(self, false, effects));
        };
        let (saved, cmds) = (node.saved.clone(), node.cmds);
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
        let of = id.to_string();
        let marks = self.marks(id);
        self.store(id, saved, cmds, effects, move |state, stored, effects| {
            let spoke = state.marks(&of) != marks;
            if stored && let Some(node) = state.nodes.get_mut(&of) {
                let latest = node.current.status;
                node.adopted(code);
                // what the plugin said while the disk was written is newer than its answer
                if spoke {
                    node.current.status = latest;
                }
            }
            then(state, stored, effects)
        })
    }

    /// Changes when the owner of `id` registers it or reports its status.
    fn marks(&self, id: &str) -> Option<(u64, u64)> {
        let node = self.nodes.get(id)?;
        Some((node.restore.health, node.current.modified_ut))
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
            let Some(job) = self.nodes.get_mut(child).filter(|j| {
                j.restore.parent == pending.binding && j.restore.revision == pending.revision
            }) else {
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
        let binding = pending.binding;
        let request = Logged::of(kind, &pending);
        let marks = self.marks(child);
        self.save_change(
            child,
            code,
            &pending,
            effects,
            move |state, stored, effects| {
                if !stored {
                    let silent = state.marks(&of) == marks;
                    if silent && let Some(job) = state.nodes.get_mut(&of) {
                        job.current.status = Status::Incomplete;
                    }
                    return message(INTERNAL_ERROR, "could not save the new job");
                }
                if binding != 0
                    && let Some(job) = state.nodes.get_mut(&of)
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
                let (latest, code) = (node.current.status, reply.status);
                let (health, of) = (pending.health, id.to_string());
                let answered = node.restore.health;
                self.save_change(
                    id,
                    code,
                    &pending,
                    effects,
                    move |state, stored, effects| {
                        let reply = if stored { reply } else { failed() };
                        let mut corrected = false;
                        if done.binding != 0
                            && let Some(node) = state.nodes.get_mut(&of)
                            && node.restore.binding == done.binding
                        {
                            corrected = node.restore.phase != Phase::Adopted;
                            node.restore.phase = Phase::Adopted;
                            // a report between the command and its answer stands, and one since the answer too
                            if answered != health && node.restore.health == answered {
                                node.current.status = latest;
                            }
                        }
                        state.completed(&done, reply, corrected, effects)
                    },
                )
            }
            Action::Enable | Action::Disable => {
                node.restore.disable_requested = false;
                let (was, cmds) = (node.saved.clone(), node.cmds);
                node.saved.user_disabled = action == Action::Disable;
                if node.saved.user_disabled == was.user_disabled {
                    return Step::Answer(self.completed(&done, reply, false, effects));
                }
                self.store(id, was, cmds, effects, move |state, stored, effects| {
                    let reply = if stored { reply } else { failed() };
                    state.completed(&done, reply, false, effects)
                })
            }
            Action::Remove => {
                let refused = || message(INTERNAL_ERROR, "could not remove saved configuration");
                let Some(op) = self.files.delete(id) else {
                    return Step::Answer(self.completed(&done, refused(), false, effects));
                };
                let (of, saves) = (id.to_string(), self.saves_of(id));
                Step::Write(
                    op,
                    Box::new(move |state, removed, effects| {
                        if !removed {
                            return state.completed(&done, refused(), false, effects);
                        }
                        done.logged.log(&reply);
                        // saved again while the file was removed: the later command stands
                        if state.saves_of(&of) == saves {
                            state.files.forget(&of);
                            state.unlist(&of);
                            state.discard(&of);
                        }
                        reply
                    }),
                )
            }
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
    fn run(self: Arc<Self>, call: Invocation, responder: Responder, catch_all: bool) {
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
            Step::Write(..) => return,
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
            state.complete(pending, reply, effects)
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
            Step::Write(op, then) => {
                let dyncfg = self.clone();
                state.writer.submit(op, move |stored| {
                    let reply = dyncfg.locked(|state, effects| then(state, stored, effects));
                    responder.respond(reply);
                });
                None
            }
            other => Some((other, responder)),
        })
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
