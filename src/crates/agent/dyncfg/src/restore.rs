// SPDX-License-Identifier: GPL-3.0-or-later
//! The restore protocol of passive collector jobs (`restore-v1`, `src/plugins.d/DYNCFG.md`): a job waits until the
//! daemon tells it which settings to use and whether it is enabled, in one message.

use std::sync::Arc;
use std::time::{Duration, Instant};

use nd_functions::{Provider, validate_payload};
use nd_plugin_proto::dyncfg::{Cmds, ConfigType, Status};

use crate::node::{
    ACCEPTED, ACCEPTED_DISABLED, Action, Node, Phase, Restore, is_job_of, is_success, status_of,
    template_of,
};
use crate::service::{Effect, ReplyTo, State};

/// The time a plugin has to answer what the daemon asks by itself.
pub(crate) const REPLAY_TIMEOUT: Duration = Duration::from_secs(10);
const UNPROCESSABLE: u16 = 422;

/// What the answer to a delivery is about.
pub(crate) struct Delivery {
    id: String,
    revision: u64,
    delivery: u64,
    health: u64,
    policy_only: bool,
    blocked: bool,
}

/// The registration that a `CONFIG id create` asks for.
pub(crate) struct Claim<'a> {
    pub generation: &'a str,
    pub role: &'a str,
}

impl State {
    pub(crate) fn parent_of(&self, id: &str) -> Option<&Node> {
        let node = self.nodes.get(id)?;
        if node.kind != ConfigType::Job {
            return None;
        }
        self.nodes.get(template_of(id)?)
    }

    /// A template protects its saved jobs from removal until it has restored them.
    pub(crate) fn waits_for_template(&self, id: &str) -> bool {
        let Some(node) = self.nodes.get(id).filter(|n| n.has_replacement()) else {
            return false;
        };
        self.parent_of(id)
            .is_some_and(|p| p.restore.published && node.restore.parent != p.restore.binding)
    }

    /// Whether a decision or an edit is still open. Expired ones are closed here.
    pub(crate) fn is_busy(&mut self, id: &str) -> bool {
        let now = self.now();
        let parent = self.parent_of(id).map(|p| p.restore.binding);
        let Some(node) = self.nodes.get_mut(id) else {
            return false;
        };
        // nobody is left who could answer
        let of = node.restore.parent;
        if node.is_abandoned() || of != 0 && parent != Some(of) {
            return false;
        }
        let r = &mut node.restore;
        if r.edit_deadline.is_some_and(|d| now >= d) {
            r.edit_deadline = None;
        }
        if r.deadline.is_some_and(|d| now >= d) {
            if matches!(r.phase, Phase::Pending | Phase::Adding) || r.via_template && !r.published {
                // before an Add is saved and published there is nothing to retry
                if r.phase != Phase::Adding {
                    r.phase = Phase::Uncertain;
                }
                node.current.status = Status::Incomplete;
            }
            r.deadline = None;
            if r.policy_pending {
                node.current.status = Status::Incomplete;
            }
        }
        matches!(r.phase, Phase::Adding | Phase::Pending | Phase::Uncertain)
            || r.via_template && !r.published
            || r.policy_pending
            || r.edit_deadline.is_some()
    }

    pub(crate) fn begin_add(
        &mut self,
        id: &str,
        parent: u64,
        revision: u64,
        deadline: Option<Instant>,
    ) {
        let binding = self.next();
        if let Some(node) = self.nodes.get_mut(id) {
            node.restore = Restore {
                phase: Phase::Adding,
                generation: format!("a{revision}"),
                parent,
                binding,
                revision,
                deadline,
                ..Restore::default()
            };
        }
    }

    /// Whether this `create` is one to act on; a stale or repeated one is ignored.
    pub(crate) fn accepts(
        &self,
        id: &str,
        kind: ConfigType,
        claim: &Claim<'_>,
        connection: &Arc<dyn Provider>,
    ) -> bool {
        let old = self.nodes.get(id);
        let same_connection = old
            .and_then(|n| n.owner.as_ref())
            .is_some_and(|o| o.is_connection(connection));
        let mut r = old.map(|n| &n.restore);
        let matches = |r: &Restore| r.published && r.generation == claim.generation;

        if kind == ConfigType::Template {
            return claim.role == "template" && !(same_connection && r.is_some_and(matches));
        }
        if kind == ConfigType::Job {
            let Some(parent) = template_of(id).and_then(|t| self.nodes.get(t)) else {
                return false;
            };
            // what a plugin that was replaced said last must not take the jobs of the new one
            let same = parent
                .owner
                .as_ref()
                .is_some_and(|o| o.is_connection(connection));
            if !parent.restore.published || !same {
                return false;
            }
            r = r.filter(|r| r.parent == parent.restore.binding);
        }

        let same = r.is_some_and(|r| r.generation == claim.generation);
        match claim.role {
            "added" => match r {
                Some(r) if r.stock_add != 0 => claim.generation == format!("a{}", r.stock_add),
                _ => same && r.is_some_and(|r| !r.published && r.phase == Phase::Adding),
            },
            // the generations of reserved jobs cannot create a node that was removed
            "publish" if claim.generation.starts_with(['s', 'a']) => {
                same && r.is_some_and(|r| r.phase != Phase::Withdrawn)
            }
            "publish" => r.is_none_or(|r| {
                r.phase == Phase::Withdrawn || if r.hidden { !same } else { same && r.published }
            }),
            "request" => {
                // a named override is restored through its template, even when a file job arrives first
                let adding = r.is_some_and(|r| r.phase == Phase::Adding || r.stock_add != 0);
                if kind == ConfigType::Job && old.is_some_and(|n| n.has_replacement() || adding) {
                    return false;
                }
                !same || !same_connection
            }
            _ => false,
        }
    }

    /// Starts the registration of a node that was just added or changed.
    pub(crate) fn start_registration(
        &mut self,
        id: &str,
        claim: Option<&Claim<'_>>,
        effects: &mut Vec<Effect>,
    ) {
        let parent = self
            .parent_of(id)
            .map(|p| (p.restore.binding, p.saved.user_disabled));
        let binding = self.next();
        let Some(node) = self.nodes.get_mut(id) else {
            return;
        };
        let Some(claim) = claim else {
            node.restore = Restore::default();
            return;
        };
        let r = &mut node.restore;
        match claim.role {
            "added" => {
                let (stock_add, edit_deadline) = (r.stock_add, r.edit_deadline);
                if stock_add != 0 {
                    let parent = parent.map_or(0, |p| p.0);
                    self.begin_add(id, parent, stock_add, edit_deadline);
                }
                if let Some(node) = self.nodes.get_mut(id) {
                    node.restore.published = true;
                    if node.restore.add_saved {
                        effects.extend(self.restore_begin(id, false));
                    }
                }
                return;
            }
            "publish"
                if !matches!(r.phase, Phase::Legacy | Phase::Withdrawn)
                    && r.generation == claim.generation =>
            {
                r.published = true;
                r.health += 1;
                if node.kind == ConfigType::Job
                    && node.restore.phase == Phase::Blocked
                    && node.has_replacement()
                {
                    node.cmds = Cmds(node.cmds.0 | Cmds::REMOVE.0);
                }
                return;
            }
            _ => {}
        }

        let reconcile = r.hidden
            && parent.is_some_and(|(_, disabled)| {
                disabled || node.saved.user_disabled || r.phase != Phase::Adopted
            });
        node.restore = Restore {
            phase: Phase::Adopted,
            generation: claim.generation.to_string(),
            parent: parent.map_or(0, |p| p.0),
            binding,
            published: true,
            ..Restore::default()
        };
        if claim.role == "request" {
            effects.extend(self.restore_begin(id, false));
        } else if reconcile {
            effects.extend(self.apply_policy(id, Action::Enable));
        }
    }

    /// The decision for one job: its settings and whether it is enabled. `retry` repeats the last one.
    pub(crate) fn restore_begin(&mut self, id: &str, retry: bool) -> Option<Effect> {
        let node = self.nodes.get(id)?;
        let parent = self.parent_of(id);
        let route_id = if node.restore.via_template {
            template_of(id)?
        } else {
            id
        };
        let route = self.nodes.get(route_id)?;
        if !route.restore.published
            || parent.is_some_and(|p| node.restore.parent != p.restore.binding)
        {
            return None;
        }
        let unknown = self.files.is_unsafe(id)
            || parent.is_some() && template_of(id).is_some_and(|t| self.files.is_unsafe(t));
        let disabled = node.saved.user_disabled
            || node.restore.disable_requested
            || parent.is_some_and(|p| p.saved.user_disabled);
        let saved = !node.restore.add_saved && node.has_replacement();
        let payload = node.saved.payload.clone().filter(|p| !p.is_empty());
        let blocked = unknown
            || node.saved.invalid_payload
            || saved
                && payload
                    .as_deref()
                    .is_none_or(|p| validate_payload(p).is_err());
        let policy = match (unknown, disabled) {
            (true, _) => "unknown",
            (false, true) => "disabled",
            (false, false) => "enabled",
        };
        let selection = if blocked {
            "blocked"
        } else if saved {
            "saved"
        } else if node.restore.add_saved || node.restore.hidden {
            "current"
        } else {
            "file"
        };
        let route_generation = route.restore.generation.clone();
        let owner = route.owner.clone();
        let source = node.saved.source.clone();

        let new_revision = self.next();
        let delivery = self.next();
        let until = self.now() + REPLAY_TIMEOUT;
        let node = self.nodes.get_mut(id)?;
        let r = &mut node.restore;
        if !retry {
            r.revision = new_revision;
        }
        let revision = r.revision;
        r.delivery = delivery;
        r.deadline = Some(until);
        r.phase = Phase::Pending;
        r.policy_pending = false;

        let mut command =
            format!("config {route_id} restore {route_generation} {revision} {policy} {selection}");
        if r.via_template {
            r.generation = format!("s{revision}");
            let name = id.rsplit_once(':').map_or(id, |(_, name)| name);
            command.push(' ');
            command.push_str(name);
        }
        Some(Effect {
            owner,
            id: route_id.to_string(),
            action: None,
            name: None,
            command,
            payload: payload.filter(|_| saved && !blocked),
            source,
            reply_to: ReplyTo::Restore(Delivery {
                id: id.to_string(),
                revision,
                delivery,
                health: r.health,
                policy_only: false,
                blocked,
            }),
        })
    }

    /// Tells a job what a change of policy of its template, or of itself, means for it.
    pub(crate) fn apply_policy(&mut self, id: &str, cmd: Action) -> Option<Effect> {
        let node = self.nodes.get(id)?;
        let parent = self.parent_of(id)?;
        let r = &node.restore;
        if r.parent != parent.restore.binding
            || matches!(r.phase, Phase::Withdrawn | Phase::Adding | Phase::Legacy)
        {
            return None;
        }
        let parent_disabled = parent.saved.user_disabled;
        let disabled =
            node.saved.user_disabled || parent_disabled || r.mutation == Some(Action::Disable);
        // a corrective Update can be running in the plugin before its answer is here
        let stop_repair =
            disabled && r.mutation == Some(Action::Update) && r.published && !r.hidden;
        let unsettled = matches!(r.phase, Phase::Pending | Phase::Uncertain | Phase::Blocked)
            || !r.published
            || r.hidden;
        if !stop_repair && unsettled {
            if cmd == Action::Restart {
                return None;
            }
            if r.published {
                self.nodes.get_mut(id)?.restore.via_template = false;
            }
            return self.restore_begin(id, false);
        }
        if cmd == Action::Restart
            && (r.policy_pending || parent_disabled || node.saved.user_disabled)
        {
            return None;
        }
        let verb = match cmd {
            Action::Restart => cmd,
            _ if disabled => Action::Disable,
            _ => Action::Enable,
        };
        let owner = node.owner.clone();
        let source = node.saved.source.clone();

        let revision = self.next();
        let delivery = self.next();
        let until = self.now() + REPLAY_TIMEOUT;
        let r = &mut self.nodes.get_mut(id)?.restore;
        r.revision = revision;
        r.delivery = delivery;
        r.deadline = Some(until);
        r.policy_pending = true;
        Some(Effect {
            owner,
            id: id.to_string(),
            action: None,
            name: None,
            command: format!(
                "config {id} {} restore-v1 {} {revision}",
                verb.name(),
                r.generation
            ),
            payload: None,
            source,
            reply_to: ReplyTo::Restore(Delivery {
                id: id.to_string(),
                revision,
                delivery,
                health: r.health,
                policy_only: true,
                blocked: false,
            }),
        })
    }

    /// The command that a Disable sends while the job has not yet taken its settings: the settings, disabled.
    pub(crate) fn pending_disable(&mut self, id: &str) -> Option<Effect> {
        let r = &mut self.nodes.get_mut(id)?.restore;
        r.disable_requested = true;
        r.via_template = !r.published;
        self.restore_begin(id, false)
    }

    /// The plugin asks again about a saved job that had to wait.
    pub(crate) fn resume_child(
        &mut self,
        id: &str,
        generation: &str,
        revision: u64,
    ) -> Option<Effect> {
        let node = self.nodes.get(id)?;
        let parent = self.parent_of(id)?;
        let r = &node.restore;
        if !parent.restore.published
            || parent.restore.generation != generation
            || r.parent != parent.restore.binding
            || r.published
            || !r.via_template
            || r.revision != revision
            || !node.has_replacement()
        {
            return None;
        }
        self.restore_begin(id, false)
    }

    fn jobs_of(&self, template: &str) -> Vec<String> {
        let jobs = self
            .nodes
            .iter()
            .filter(|(id, n)| n.kind == ConfigType::Job && is_job_of(id, template));
        jobs.map(|(id, _)| id.clone()).collect()
    }

    /// A new template registration (`None`), or a command on a template, goes to each of its jobs.
    pub(crate) fn restore_children(
        &mut self,
        template: &str,
        cmd: Option<Action>,
        effects: &mut Vec<Effect>,
    ) {
        for id in self.jobs_of(template) {
            let Some(parent) = self.nodes.get(template) else {
                return;
            };
            let binding = parent.restore.binding;
            if let Some(cmd) = cmd {
                effects.extend(self.apply_policy(&id, cmd));
                continue;
            }
            self.restore_child(&id, binding, effects);
        }
    }

    /// A job that a user saved, for the registration `parent` of its template.
    pub(crate) fn restore_child(&mut self, id: &str, parent: u64, effects: &mut Vec<Effect>) {
        if self.retire_private_child(id, parent) {
            return;
        }
        let binding = self.next();
        let Some(node) = self.nodes.get_mut(id) else {
            return;
        };
        if !node.has_replacement() || node.restore.parent == parent {
            return;
        }
        node.restore = Restore {
            parent,
            binding,
            via_template: true,
            ..Restore::default()
        };
        node.let_go = false;
        effects.extend(self.restore_begin(id, false));
    }

    /// Answers to what a replaced template reserved will not come. True when the node is gone.
    pub(crate) fn retire_private_child(&mut self, id: &str, parent: u64) -> bool {
        let Some(node) = self.nodes.get(id) else {
            return true;
        };
        let r = &node.restore;
        if r.parent == parent || !r.hidden && r.phase != Phase::Adding && !node.is_abandoned() {
            return false;
        }
        let keep = node.saved.saves != 0 || self.files.is_present(id);
        self.unlist(id);
        if keep {
            if let Some(node) = self.nodes.get_mut(id) {
                node.let_go = true;
                node.restore = Restore {
                    phase: Phase::Withdrawn,
                    ..Restore::default()
                };
            }
            return false;
        }
        self.discard(id);
        true
    }

    pub(crate) fn delivered(&mut self, d: &Delivery, code: u16) {
        let parent = self.parent_of(&d.id).map(|p| p.restore.binding);
        let Some(node) = self.nodes.get_mut(&d.id) else {
            return;
        };
        let replacement = node.has_replacement();
        let r = &mut node.restore;
        if r.phase == Phase::Withdrawn
            || r.revision != d.revision
            || r.delivery != d.delivery
            || r.parent != 0 && parent != Some(r.parent)
        {
            return;
        }
        if r.published {
            r.deadline = None;
        }
        if d.policy_only {
            r.policy_pending = !is_success(code);
            if r.policy_pending {
                node.current.status = Status::Incomplete;
            }
        } else if !d.blocked && (code == ACCEPTED || code == ACCEPTED_DISABLED) {
            r.phase = Phase::Adopted;
            node.plugin_rejected = false;
            node.saved.status = status_of(code);
            if r.health == d.health {
                node.current.status = node.saved.status;
            }
        } else if code == UNPROCESSABLE {
            r.phase = Phase::Blocked;
            node.plugin_rejected = true;
            node.current.status = Status::Failed;
            if node.kind == ConfigType::Job && replacement {
                node.cmds = Cmds(node.cmds.0 | Cmds::REMOVE.0);
            }
        } else {
            r.phase = Phase::Uncertain;
            node.current.status = Status::Incomplete;
        }
    }
}
