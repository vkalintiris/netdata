// SPDX-License-Identifier: GPL-3.0-or-later
//! The configurations of the local host: who registers them, and what is repeated to them.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use nd_functions::{
    Access, HostFunctions, Invocation, Origin, Provider, Responder, validate_payload,
};
use nd_plugin_proto::command::{Config, ConfigAction, ConfigCreate};
use nd_plugin_proto::dyncfg::{Cmds, ConfigType, SourceType, Status};
use tokio::runtime::Handle;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::call::{Method, Turn};
use crate::daemon::{Configurable, Declaration, Request};
use crate::files::{self, Store};
use crate::node::{
    Action, Current, Node, Owner, Protocol, Saved, ends_the_plugin, is_job_of, is_success,
    is_valid_id, now_ut, sanitize_cmds, status_of, template_of,
};
use crate::outbox::{Change, Outbox, definition};
use crate::registration::{Edit, Revision, Route, Stage};
use crate::restore::{Claim, Delivery, REPLAY_TIMEOUT};
use crate::tree::Agent;
use crate::writer::Writer;

const SIGNED_ID: u32 = 1 << 0;
const SAME_SPACE: u32 = 1 << 1;
const COMMERCIAL_SPACE: u32 = 1 << 2;
const ANONYMOUS_DATA: u32 = 1 << 3;
const VIEW_AGENT_CONFIG: u32 = 1 << 5;
const EDIT_AGENT_CONFIG: u32 = 1 << 6;
const DEFAULT_VIEW: Access = Access(SIGNED_ID | SAME_SPACE | VIEW_AGENT_CONFIG);
const DEFAULT_EDIT: Access = Access(SIGNED_ID | SAME_SPACE | COMMERCIAL_SPACE | EDIT_AGENT_CONFIG);
/// What the daemon has when it repeats a command by itself.
const ALL_ACCESS: Access = Access((1 << 11) - 1);

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where the files are, and whose configurations these are.
#[derive(Clone, Debug)]
pub struct Settings {
    /// Saved configurations are in `config/` under it.
    pub varlib_dir: PathBuf,
    /// Schema files are in `schema.d/` under these two.
    pub user_config_dir: PathBuf,
    pub stock_config_dir: PathBuf,
    /// The machine GUID of the local host.
    pub host: Uuid,
}

/// Where the schema files are.
pub(crate) struct SchemaDirs([PathBuf; 2]);

impl SchemaDirs {
    pub(crate) fn find(&self, id: &str) -> Option<Vec<u8>> {
        let [user, stock] = &self.0;
        files::schema([user, stock], id)
    }
}

/// Where the answer to something the daemon sent by itself goes.
pub(crate) enum ReplyTo {
    /// A repeat of the enabled state or of saved settings.
    Replay {
        id: String,
        serial: u64,
        action: Action,
    },
    Restore(Delivery),
}

/// A command the daemon sends by itself, after it has let go of its lock.
pub(crate) struct Effect {
    pub(crate) owner: Option<Owner>,
    /// The configuration that gets it.
    pub(crate) id: String,
    /// `None` for a command of the restore protocol, which only plugins get.
    pub(crate) action: Option<Action>,
    pub(crate) name: Option<String>,
    pub(crate) command: String,
    pub(crate) payload: Option<Arc<[u8]>>,
    pub(crate) source: String,
    pub(crate) reply_to: ReplyTo,
}

pub(crate) struct State {
    pub(crate) nodes: BTreeMap<String, Node>,
    pub(crate) files: Store,
    pub(crate) host: Uuid,
    pub(crate) schema_dirs: SchemaDirs,
    pub(crate) writer: Writer,
    /// The configurations whose file is being changed, and the commands that save too and wait for that.
    pub(crate) writing: BTreeMap<String, VecDeque<(Turn, Responder)>>,
    /// What to do once the lock is released.
    changes: Vec<Change>,
    me: Weak<DynCfg>,
    counter: u64,
    /// The time that a test wants it to be.
    #[cfg(test)]
    pub clock: Option<Instant>,
}

/// What a registration brings.
struct Spec<'a> {
    id: &'a str,
    path: String,
    status: Status,
    kind: ConfigType,
    source_type: SourceType,
    source: String,
    cmds: Cmds,
    view_access: Access,
    edit_access: Access,
    owner: Owner,
    claim: Option<Claim<'a>>,
}

impl State {
    pub(crate) fn now(&self) -> Instant {
        #[cfg(test)]
        if let Some(clock) = self.clock {
            return clock;
        }
        Instant::now()
    }

    pub(crate) fn next(&mut self) -> u64 {
        self.counter += 1;
        self.counter
    }

    /// Adds a node, or merges into the one of the same id. What users saved stays.
    pub(crate) fn merge(&mut self, id: &str, new: Node, replace_owner: bool) {
        let serial = self.next();
        match self.nodes.get_mut(id) {
            Some(node) => {
                node.host = new.host;
                node.path = new.path;
                node.cmds = new.cmds;
                node.kind = new.kind;
                node.view_access = new.view_access;
                node.edit_access = new.edit_access;
                node.current = Current {
                    created_ut: node.current.created_ut.min(new.current.created_ut),
                    modified_ut: node.current.modified_ut.max(new.current.modified_ut),
                    ..new.current
                };
                if node.owner.is_none() || replace_owner {
                    let old = std::mem::replace(&mut node.owner, new.owner);
                    self.changes
                        .extend(old.map(|owner| Change::Release { _owner: owner }));
                    node.sync = new.sync;
                }
                if replace_owner {
                    node.registrations += 1;
                    node.reports += 1;
                    node.let_go = false;
                }
            }
            None => {
                self.nodes.insert(id.to_string(), Node { serial, ..new });
            }
        }
    }

    /// Registers the Function `config <id>`, after the lock.
    fn list(&mut self, id: &str) {
        let Some(node) = self.nodes.get_mut(id) else {
            return;
        };
        let Some(owner) = node.owner.clone() else {
            return;
        };
        node.listed = true;
        self.changes.push(Change::List {
            name: format!("config {id}"),
            access: Access(node.view_access.0 & node.edit_access.0),
            method: Method::new(self.me.clone(), Some(owner), false),
        });
    }

    pub(crate) fn unlist(&mut self, id: &str) {
        if let Some(node) = self.nodes.get_mut(id) {
            node.listed = false;
        }
        self.changes.push(Change::Unlist(format!("config {id}")));
    }

    /// Keeps the owner until the lock is released: its last reference must not be dropped under it.
    fn hold(&mut self, owner: &Owner) {
        let owner = owner.clone();
        self.changes.push(Change::Release { _owner: owner });
    }

    /// Forgets a configuration.
    pub(crate) fn discard(&mut self, id: &str) {
        if let Some(owner) = self.nodes.remove(id).and_then(|n| n.owner) {
            self.changes.push(Change::Release { _owner: owner });
        }
    }

    /// A repeat of `action` for a configuration, if its owner can take it.
    pub(crate) fn replay(&mut self, id: &str, action: Action) -> Option<Effect> {
        let node = self.nodes.get(id)?;
        let route_id = if action == Action::Add {
            template_of(id)?
        } else {
            id
        };
        let route = self.nodes.get(route_id)?;
        if !node.is_plain()
            || !route.is_plain()
            || !route.cmds.contains(action.cmd())
            || !route.is_available()
        {
            return None;
        }
        let payload = if matches!(action, Action::Add | Action::Update) {
            if node.saved.source_type != SourceType::Dyncfg {
                return None;
            }
            Some(node.saved.payload.clone().filter(|p| !p.is_empty())?)
        } else {
            None
        };
        let name = (action == Action::Add).then(|| id.rsplit_once(':').map_or("", |n| n.1));
        let mut command = format!("config {route_id} {}", action.name());
        if let Some(name) = name {
            command.push(' ');
            command.push_str(name);
        }
        let effect = Effect {
            owner: route.owner.clone(),
            id: route_id.to_string(),
            action: Some(action),
            name: name.map(str::to_string),
            command,
            payload,
            source: node.saved.source.clone(),
            reply_to: ReplyTo::Replay {
                id: id.to_string(),
                serial: node.serial,
                action,
            },
        };
        if let Some(node) = self.nodes.get_mut(id) {
            node.replays += 1;
        }
        Some(effect)
    }

    fn replayed(&mut self, id: &str, serial: u64, action: Action, code: u16) {
        let Some(node) = self.nodes.get_mut(id) else {
            return;
        };
        if node.serial != serial || !node.is_plain() {
            return;
        }
        node.reports += 1;
        if !is_success(code) {
            tracing::error!(
                "DYNCFG: received response code {code} on request to id '{id}', cmd: {}",
                action.name()
            );
            if matches!(action, Action::Add | Action::Update) {
                node.plugin_rejected = true;
            }
            return;
        }
        match action {
            Action::Add | Action::Update => {
                node.saved.status = status_of(code);
                node.adopted(code);
            }
            Action::Disable => {
                node.saved.status = Status::Disabled;
                node.current.status = Status::Disabled;
            }
            Action::Enable => {
                node.saved.status = status_of(code);
                node.current.status = node.saved.status;
            }
            _ => {}
        }
    }

    /// Whether a plugin's line is about the registration it published.
    fn matches(
        &self,
        id: &str,
        connection: Option<&Arc<dyn Provider>>,
        generation: Option<&str>,
    ) -> bool {
        let Some(node) = self.nodes.get(id) else {
            return false;
        };
        if let Some(connection) = connection
            && !node
                .owner
                .as_ref()
                .is_some_and(|o| o.is_connection(connection))
        {
            return false;
        }
        match generation {
            None => node.is_plain(),
            Some(g) => node
                .registration()
                .is_some_and(|r| r.is_announced() && r.generation == g),
        }
    }

    fn delete(
        &mut self,
        id: &str,
        connection: Option<&Arc<dyn Provider>>,
        generation: Option<&str>,
    ) {
        if !self.matches(id, connection, generation) {
            return;
        }
        self.unlist(id);
        let present = self.files.is_present(id);
        let Some(node) = self.nodes.get_mut(id) else {
            return;
        };
        let r = node.registration_mut();
        let removed = |action: Option<Edit>| action.is_some_and(|e| e.action == Action::Remove);
        if let Some(edit) = r.as_ref().and_then(|r| r.adding) {
            self.begin_add(id, edit);
        } else if let Some(r) = r.filter(|r| removed(r.edit)) {
            // the accepted Remove deletes the node; if its answer is lost, nobody offers the job and nothing is expected
            // of the plugin, so that a user can remove it
            r.stage = Stage::Removed;
            r.route = Route::Private;
            r.deadline = None;
        } else if node.saved.saves == 0 && !present {
            self.discard(id);
        } else {
            node.let_go = true;
            if generation.is_some() {
                node.protocol = Protocol::Withdrawn;
            }
        }
    }

    /// The plugin takes a stock job off the list but keeps retrying it.
    fn unlisted_by_plugin(
        &mut self,
        id: &str,
        connection: &Arc<dyn Provider>,
        generation: &str,
    ) -> Option<Effect> {
        if !self.matches(id, Some(connection), Some(generation)) {
            return None;
        }
        let parent_disabled = self.parent_of(id)?.saved.user_disabled;
        let node = self.nodes.get_mut(id)?;
        let user_disabled = node.saved.user_disabled;
        let r = node.registration_mut()?;
        if r.route == Route::Hidden {
            return None;
        }
        r.route = Route::Hidden;
        let tell = r.policy_pending || parent_disabled || user_disabled || r.disable_requested;
        if !tell {
            return None;
        }
        self.apply_policy(id, Action::Enable)
    }

    fn report(
        &mut self,
        id: &str,
        status: Status,
        connection: Option<&Arc<dyn Provider>>,
        generation: Option<&str>,
    ) {
        if status == Status::None {
            tracing::error!("DYNCFG: status provided to id '{id}' is invalid. Ignoring it.");
            return;
        }
        if !self.matches(id, connection, generation) {
            return;
        }
        if let Some(node) = self.nodes.get_mut(id)
            && !node.is_hidden()
        {
            node.current.status = status;
            node.reports += 1;
        }
    }

    /// A registration, and what it brings back from the saved state.
    fn add(&mut self, host: Uuid, spec: Spec<'_>, effects: &mut Vec<Effect>) -> bool {
        let id = spec.id;
        // a refused registration may hold the only reference
        self.hold(&spec.owner);
        if !is_valid_id(id) {
            tracing::error!("DYNCFG: id '{id}' is invalid. Ignoring dynamic configuration for it.");
            return false;
        }
        let template = template_of(id).and_then(|t| self.nodes.get(t));
        if spec.kind == ConfigType::Job && template.is_none_or(|t| t.kind != ConfigType::Template) {
            tracing::error!(
                "DYNCFG: job id '{id}' does not have a registered template. Ignoring dynamic configuration for it."
            );
            return false;
        }
        let cmds = sanitize_cmds(spec.kind, spec.source_type, spec.cmds);
        if cmds != spec.cmds {
            let names = |c: Cmds| c.names().collect::<Vec<_>>().join(" ");
            tracing::info!(
                "DYNCFG: id '{id}' was declared with cmds: {}, but they have sanitized to: {}",
                names(spec.cmds),
                names(cmds)
            );
        }
        if let (Some(claim), Owner::Plugin(connection)) = (&spec.claim, &spec.owner) {
            if !self.accepts(id, spec.kind, claim, connection) {
                return true;
            }
        } else if let Owner::Plugin(connection) = &spec.owner {
            // a connection that negotiated the restore protocol for this id keeps to it
            let negotiated = self.nodes.get(id).is_some_and(|n| {
                !n.is_plain()
                    && n.owner
                        .as_ref()
                        .is_some_and(|o| o.is_connection(connection))
            });
            if negotiated {
                return true;
            }
        }

        let default = |access: Access, or: Access| if access.0 == 0 { or } else { access };
        let now = now_ut();
        let node = Node {
            serial: 0,
            host,
            path: spec.path,
            cmds,
            kind: spec.kind,
            view_access: default(spec.view_access, DEFAULT_VIEW),
            edit_access: default(spec.edit_access, DEFAULT_EDIT),
            current: Current {
                status: spec.status,
                source_type: spec.source_type,
                source: spec.source,
                created_ut: now,
                modified_ut: now,
            },
            saved: Saved::default(),
            restart_required: false,
            plugin_rejected: false,
            sync: matches!(spec.owner, Owner::Daemon(_)),
            listed: false,
            owner: Some(spec.owner),
            registrations: 1,
            replays: 0,
            reports: 0,
            let_go: false,
            protocol: Protocol::Plain,
        };
        self.merge(id, node, true);

        let mut deliveries = Vec::new();
        self.start_registration(id, spec.claim.as_ref(), &mut deliveries);
        let registered = self.nodes.get(id).is_some_and(|n| n.binding().is_some());
        self.list(id);

        if spec.claim.is_some() {
            effects.append(&mut deliveries);
            if spec.kind == ConfigType::Template && registered {
                self.restore_children(id, None, effects);
            }
            return true;
        }
        self.replay_saved(id, effects);
        true
    }

    /// Without the restore protocol: the enabled state, then the saved settings.
    fn replay_saved(&mut self, id: &str, effects: &mut Vec<Effect>) {
        let Some(node) = self.nodes.get(id) else {
            return;
        };
        let (kind, source_type) = (node.kind, node.current.source_type);

        if kind != ConfigType::Template && node.cmds.0 & (Cmds::ENABLE.0 | Cmds::DISABLE.0) != 0 {
            let template_disabled = kind == ConfigType::Job
                && self.parent_of(id).is_some_and(|p| p.saved.user_disabled);
            let disabled = node.saved.user_disabled
                || node.current.status == Status::Disabled
                || template_disabled;
            let action = if disabled {
                Action::Disable
            } else {
                Action::Enable
            };
            effects.extend(self.replay(id, action));
        }

        match kind {
            // a job registered as the user's own has the settings already
            ConfigType::Job if source_type == SourceType::Dyncfg => {}
            ConfigType::Template => {
                let jobs: Vec<String> = self
                    .nodes
                    .keys()
                    .filter(|job| is_job_of(job, id))
                    .cloned()
                    .collect();
                for job in jobs {
                    self.replay_job(&job, effects);
                }
            }
            _ => effects.extend(self.replay(id, Action::Update)),
        }
    }

    /// A job that a user saved, for a template without the restore protocol.
    fn replay_job(&mut self, job: &str, effects: &mut Vec<Effect>) {
        if self.retire_private_child(job, None) {
            return;
        }
        if let Some(node) = self.nodes.get_mut(job)
            && node.kind == ConfigType::Job
            && node.saved.source_type == SourceType::Dyncfg
        {
            node.protocol = Protocol::Plain;
            node.let_go = false;
            effects.extend(self.replay(job, Action::Add));
        }
    }

    /// An owner registered `id`, or its template, and could not get what is saved for it now.
    pub(crate) fn offer_again(&mut self, id: &str, effects: &mut Vec<Effect>) {
        let Some(node) = self.nodes.get(id) else {
            return;
        };
        if node.kind == ConfigType::Template {
            return self.apply_to_jobs(id, Action::Enable, effects);
        }
        // a job that the plugin itself has registered has a way of its own
        if let Some(parent) = self.parent_of(id)
            && (!node.listed
                || node
                    .owner
                    .as_ref()
                    .is_some_and(|o| o.is_replaced_by(parent.owner.as_ref())))
        {
            if parent.binding().is_some() {
                effects.extend(self.restore_child(id));
            } else {
                self.replay_job(id, effects);
            }
        } else if node.is_plain() {
            let has_older = node.current.source_type == SourceType::Dyncfg;
            self.replay_saved(id, effects);
            if has_older {
                effects.extend(self.replay(id, Action::Update));
            }
        } else {
            effects.extend(self.decide(id));
        }
    }
}

/// The configurations of the local host. See the crate documentation.
pub struct DynCfg {
    pub(crate) state: Mutex<State>,
    /// The plugin call that each command in progress waits for.
    pub(crate) in_flight: Mutex<HashMap<Uuid, Arc<dyn Provider>>>,
    host: Uuid,
    pub(crate) runtime: Handle,
    functions: Arc<HostFunctions>,
    outbox: Outbox,
    /// Not in the state: it is called without that lock.
    agent: Mutex<Box<dyn Fn() -> Agent + Send>>,
}

impl DynCfg {
    /// Reads the saved configurations and registers the Function `config` on the local host's `functions`.
    /// Call it before any plugin starts. `agent` describes this agent in the tree.
    ///
    /// `agent`, the hooks of `functions` and the drops of the handlers run without the lock of the state, so they may
    /// call back; `agent` must not ask for the tree.
    pub fn new(
        settings: Settings,
        functions: Arc<HostFunctions>,
        runtime: Handle,
        agent: impl Fn() -> Agent + Send + 'static,
    ) -> Arc<Self> {
        let (files, saved) = Store::load(&settings.varlib_dir);
        let host = settings.host;
        let schema_dirs = SchemaDirs([settings.user_config_dir, settings.stock_config_dir]);
        let dyncfg = Arc::new_cyclic(|me| Self {
            state: Mutex::new(State {
                nodes: BTreeMap::new(),
                files,
                host,
                schema_dirs,
                writer: Writer::new(runtime.clone()),
                writing: BTreeMap::new(),
                changes: Vec::new(),
                me: me.clone(),
                counter: 0,
                #[cfg(test)]
                clock: None,
            }),
            in_flight: Mutex::default(),
            host,
            runtime,
            functions: functions.clone(),
            outbox: Outbox::default(),
            agent: Mutex::new(Box::new(agent)),
        });
        {
            // saved configurations have no owner, so this leaves nothing to deliver
            let mut state = lock(&dyncfg.state);
            for (id, mut node) in saved {
                // C leaves them open to anybody until the owner comes back
                node.view_access = DEFAULT_VIEW;
                node.edit_access = DEFAULT_EDIT;
                if !is_valid_id(&id) {
                    tracing::error!(
                        "DYNCFG: ignoring the saved configuration of invalid id '{id}'"
                    );
                } else if !state.nodes.contains_key(&id) {
                    state.merge(&id, node, false);
                }
            }
        }
        let definition = definition(b"config", Access(ANONYMOUS_DATA));
        let method = Method::new(Arc::downgrade(&dyncfg), None, true);
        functions.register(Origin::Daemon, definition, Arc::new(method));
        dyncfg
    }

    /// For the stop of the daemon, when no new commands come: waits until what was saved is on the disk, at most for
    /// `limit`. Returns how many changes are not. It blocks.
    pub fn wait_for_writes(&self, limit: Duration) -> usize {
        let writes = lock(&self.state).writer.shared();
        writes.wait(limit)
    }

    /// Runs `f` under the lock, then does outside it what `f` changed.
    pub(crate) fn update<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        let (result, ticket) = {
            let mut state = lock(&self.state);
            let result = f(&mut state);
            let changes = std::mem::take(&mut state.changes);
            (result, self.outbox.push(changes))
        };
        if let Some(ticket) = ticket {
            self.outbox.deliver(ticket, &self.functions);
        }
        result
    }

    /// [`Self::update`], then sends what `f` asked to send.
    pub(crate) fn locked<T>(
        self: &Arc<Self>,
        f: impl FnOnce(&mut State, &mut Vec<Effect>) -> T,
    ) -> T {
        let mut effects = Vec::new();
        let result = self.update(|state| f(state, &mut effects));
        self.send(effects);
        result
    }

    pub(crate) fn agent(&self) -> Agent {
        (lock(&self.agent))()
    }

    /// A `CONFIG` line of a local plugin; `connection` is the provider of its Functions. `false` for a line that
    /// is a protocol error, as with any other keyword. An id that only we refuse costs the plugin that configuration.
    pub fn config(self: &Arc<Self>, line: &Config<'_>, connection: &Arc<dyn Provider>) -> bool {
        let id = std::str::from_utf8(line.id).unwrap_or_default();
        if !is_valid_id(id) && !ends_the_plugin(line.id) {
            tracing::error!(
                "DYNCFG: id '{}' cannot be used. Ignoring dynamic configuration for it.",
                String::from_utf8_lossy(line.id)
            );
            return true;
        }
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let generation = |g: Option<&[u8]>| g.map(text);
        match line.action {
            ConfigAction::Create(create) => self.create(id, &create, connection),
            ConfigAction::Delete {
                generation: g,
                unlist,
            } => {
                let g = generation(g);
                self.locked(|state, effects| match &g {
                    Some(g) if unlist => {
                        effects.extend(state.unlisted_by_plugin(id, connection, g));
                    }
                    _ => state.delete(id, Some(connection), g.as_deref()),
                });
                true
            }
            ConfigAction::Status {
                status,
                generation: g,
            } => {
                let g = generation(g);
                self.update(|state| state.report(id, status, Some(connection), g.as_deref()));
                true
            }
            ConfigAction::Resume {
                generation: g,
                revision,
            } => {
                let g = text(g);
                self.locked(|state, effects| {
                    let owns =
                        state.matches(template_of(id).unwrap_or(""), Some(connection), Some(&g));
                    if owns {
                        effects.extend(state.resume_child(id, &g, Revision(revision)));
                    }
                });
                true
            }
            ConfigAction::Unknown(action) => {
                tracing::warn!(
                    "DYNCFG: unknown action '{}' received from plugin",
                    text(action)
                );
                true
            }
        }
    }

    fn create(
        self: &Arc<Self>,
        id: &str,
        create: &ConfigCreate<'_>,
        connection: &Arc<dyn Provider>,
    ) -> bool {
        let text = |bytes: Option<&[u8]>| {
            bytes.map_or_else(String::new, |b| String::from_utf8_lossy(b).into_owned())
        };
        let restore = create
            .restore
            .map(|r| (text(Some(r.generation)), text(r.role)));
        if restore.as_ref().is_some_and(|(_, role)| role.is_empty()) {
            return false;
        }
        let spec = Spec {
            id,
            path: text(create.path),
            status: create.status,
            kind: create.config_type,
            source_type: create.source_type,
            source: text(create.source),
            cmds: create.cmds,
            view_access: create.view_access,
            edit_access: create.edit_access,
            owner: Owner::Plugin(connection.clone()),
            claim: restore
                .as_ref()
                .map(|(generation, role)| Claim { generation, role }),
        };
        let host = self.host;
        self.locked(|state, effects| state.add(host, spec, effects))
    }

    /// Registers a configuration of the daemon, and repeats to `handler` what users saved for it, before it
    /// returns. `false` when the id is refused.
    pub fn add(
        self: &Arc<Self>,
        declaration: &Declaration<'_>,
        handler: Arc<dyn Configurable>,
    ) -> bool {
        let d = declaration;
        let spec = Spec {
            id: d.id,
            path: d.path.to_string(),
            status: d.status,
            kind: d.config_type,
            source_type: d.source_type,
            source: d.source.to_string(),
            cmds: d.cmds,
            view_access: d.view_access,
            edit_access: d.edit_access,
            owner: Owner::Daemon(handler),
            claim: None,
        };
        let host = self.host;
        self.locked(|state, effects| state.add(host, spec, effects))
    }

    /// The daemon no longer offers this configuration. Its saved file stays.
    pub fn remove(&self, id: &str) {
        self.update(|state| state.delete(id, None, None));
    }

    /// Reports the state of a configuration of the daemon.
    pub fn status(&self, id: &str, status: Status) {
        self.update(|state| state.report(id, status, None, None));
    }

    pub fn is_user_disabled(&self, id: &str) -> bool {
        self.update(|state| state.nodes.get(id).is_some_and(|n| n.saved.user_disabled))
    }

    pub fn exists(&self, id: &str) -> bool {
        self.update(|state| state.nodes.contains_key(id))
    }

    /// Whether a configuration with this id could be saved: ids become file names.
    pub fn can_store(id: &str) -> bool {
        is_valid_id(id) && Store::can_name(id)
    }

    /// Sends what the daemon asks by itself. The daemon's own handlers answer at once.
    pub(crate) fn send(self: &Arc<Self>, effects: Vec<Effect>) {
        for effect in effects {
            let reply_to = effect.reply_to;
            let provider = match effect.owner {
                Some(Owner::Plugin(provider)) => provider,
                Some(Owner::Daemon(handler)) => {
                    let Some(action) = effect.action else {
                        self.answered(reply_to, 503);
                        continue;
                    };
                    let reply = handler.handle(&Request {
                        id: &effect.id,
                        action,
                        name: effect.name.as_deref(),
                        payload: effect.payload.as_deref(),
                        source: &effect.source,
                        saved: true,
                    });
                    self.answered(reply_to, reply.status);
                    continue;
                }
                None => {
                    self.answered(reply_to, 503);
                    continue;
                }
            };
            let payload = effect.payload.filter(|p| !p.is_empty());
            if provider.needs_valid_payload()
                && payload
                    .as_deref()
                    .is_some_and(|p| validate_payload(p).is_err())
            {
                self.answered(reply_to, 400);
                continue;
            }
            let transaction = Uuid::new_v4();
            let cancelled = CancellationToken::new();
            let (done, answered) = oneshot::channel::<()>();
            let dyncfg = self.clone();
            let responder = Responder::new(move |reply| {
                dyncfg.answered(reply_to, reply.map_or(503, |r| r.status));
                let _ = done.send(());
            });
            provider.start(
                Invocation {
                    transaction,
                    command: effect.command,
                    access: ALL_ACCESS,
                    source: effect.source,
                    payload,
                    timeout_s: REPLAY_TIMEOUT.as_secs() as i32,
                    cancelled: cancelled.clone(),
                },
                responder,
            );
            self.runtime.spawn(async move {
                if tokio::time::timeout(REPLAY_TIMEOUT, answered)
                    .await
                    .is_err()
                {
                    cancelled.cancel();
                    provider.cancel(transaction);
                }
            });
        }
    }

    fn answered(&self, reply_to: ReplyTo, code: u16) {
        self.update(|state| match reply_to {
            ReplyTo::Replay { id, serial, action } => state.replayed(&id, serial, action, code),
            ReplyTo::Restore(delivery) => state.delivered(&delivery, code),
        });
    }
}
