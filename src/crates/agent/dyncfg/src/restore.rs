// SPDX-License-Identifier: GPL-3.0-or-later
//! The daemon's side of the restore protocol: which registrations are taken, what a job is told, and what its answers
//! mean. The states are in [`crate::registration`].

use std::fmt::Write;
use std::sync::Arc;
use std::time::Duration;

use nd_functions::{Provider, validate_payload};
use nd_plugin_proto::dyncfg::{Cmds, ConfigType, Status};

use crate::node::{
    ACCEPTED, ACCEPTED_DISABLED, Action, Node, Protocol, is_job_of, is_success, status_of,
    template_of,
};
use crate::registration::{
    Binding, DeliveryId, Registration, Revision, Route, Stage, added, offered,
};
use crate::service::{Effect, ReplyTo, State};

/// The time a plugin has to answer what the daemon asks by itself.
pub(crate) const REPLAY_TIMEOUT: Duration = Duration::from_secs(10);
/// The plugin refuses the settings.
pub(crate) const UNPROCESSABLE: u16 = 422;

/// What the answer to a delivery is about.
pub(crate) struct Delivery {
    /// The job.
    id: String,
    revision: Revision,
    delivery: DeliveryId,
    /// What the job had reported when it was sent: a later report is newer than the answer.
    reports: u64,
    about: About,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum About {
    Decision,
    /// A decision that tells the plugin to refuse the job, since its saved settings cannot be used.
    Blocked,
    /// Enable, Disable or Restart.
    Policy,
}

/// The registration that a `CONFIG id create` asks for.
pub(crate) struct Claim<'a> {
    pub(crate) generation: &'a str,
    pub(crate) role: &'a str,
}

/// The words of a decision, and the settings that go with it.
struct Choice {
    policy: &'static str,
    selection: &'static str,
    payload: Option<Arc<[u8]>>,
    about: About,
}

impl State {
    pub(crate) fn parent_of(&self, id: &str) -> Option<&Node> {
        let node = self.nodes.get(id)?;
        if node.kind != ConfigType::Job {
            return None;
        }
        self.nodes.get(template_of(id)?)
    }

    /// The registration of the template of a job.
    pub(crate) fn template_binding(&self, id: &str) -> Option<Binding> {
        self.parent_of(id)?.binding()
    }

    pub(crate) fn next_binding(&mut self) -> Binding {
        Binding(self.next())
    }

    /// The numbers of a message.
    fn next_delivery(&mut self) -> (Revision, DeliveryId) {
        let revision = Revision(self.next());
        (revision, DeliveryId(self.next()))
    }

    /// A template protects its saved jobs from removal until it has restored them.
    pub(crate) fn waits_for_template(&self, id: &str) -> bool {
        let Some(node) = self.nodes.get(id).filter(|n| n.has_replacement()) else {
            return false;
        };
        let of = node.registration().and_then(|r| r.parent);
        let template = self.template_binding(id);
        template.is_some() && of != template
    }

    /// Whether a decision or an edit is still open. Expired ones are closed here.
    pub(crate) fn is_busy(&mut self, id: &str) -> bool {
        let now = self.now();
        let parent = self.template_binding(id);
        let Some(node) = self.nodes.get_mut(id) else {
            return false;
        };
        let abandoned = node.is_abandoned();
        let Some(r) = node.registration_mut() else {
            return false;
        };
        // nobody is left who could answer
        if abandoned || !r.is_of(parent) {
            return false;
        }
        let expired = r.expire(now);
        let busy = r.is_busy(now);
        if expired {
            node.current.status = Status::Incomplete;
        }
        busy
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
        let mut r = old.and_then(Node::registration);

        if kind == ConfigType::Template {
            let repeated = r.is_some_and(|r| r.is_announced() && r.generation == claim.generation);
            return claim.role == "template" && !(same_connection && repeated);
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
            if parent.binding().is_none() || !same {
                return false;
            }
            r = r.filter(|r| r.parent == parent.binding());
        }

        let same = r.is_some_and(|r| r.generation == claim.generation);
        match claim.role {
            "added" => match r.and_then(|r| r.adding) {
                Some(edit) => claim.generation == added(edit.revision),
                None => {
                    same && r.is_some_and(|r| r.route == Route::Private && r.stage == Stage::Adding)
                }
            },
            // the generations of reserved jobs cannot create a node that was removed
            "publish" if claim.generation.starts_with(['s', 'a']) => {
                same && r.is_some_and(|r| r.stage != Stage::Removed)
            }
            "publish" => match r {
                Some(r) if r.stage == Stage::Removed => true,
                Some(r) => match r.route {
                    // it is listed again, and then it is another registration
                    Route::Hidden => !same,
                    Route::Published => same,
                    Route::Private | Route::ViaTemplate => false,
                },
                None => kind == ConfigType::Job || old.is_none_or(|n| !n.is_plain()),
            },
            "request" => {
                // a named override is restored through its template, even when a file job arrives first
                let adding = r.is_some_and(|r| r.stage == Stage::Adding || r.adding.is_some());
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
        let binding = self.next_binding();
        let parent = self.template_binding(id);
        let template_disabled = self.parent_of(id).is_some_and(|p| p.saved.user_disabled);
        let Some(node) = self.nodes.get_mut(id) else {
            return;
        };
        let Some(claim) = claim else {
            node.protocol = Protocol::Plain;
            return;
        };
        if claim.role == "added" {
            return self.start_added(id, effects);
        }
        let old = node.registration_mut();
        if claim.role == "publish"
            && let Some(r) = old
            && r.generation == claim.generation
            && r.stage != Stage::Removed
        {
            r.route = Route::Published;
            let blocked = r.stage == Stage::Blocked;
            if blocked && node.kind == ConfigType::Job && node.has_replacement() {
                node.cmds = Cmds(node.cmds.0 | Cmds::REMOVE.0);
            }
            return;
        }

        // while it was hidden it could miss a policy
        let missed = node.registration().is_some_and(|r| {
            r.route == Route::Hidden
                && (template_disabled || node.saved.user_disabled || r.stage != Stage::Adopted)
        });
        let new = Registration::published(claim.generation, binding, parent);
        node.protocol = Protocol::Restore(new);
        if claim.role == "request" {
            effects.extend(self.decide(id));
        } else if missed {
            effects.extend(self.apply_policy(id, Action::Enable));
        }
    }

    /// The plugin announces the job that a user adds. Its answer to the Add can still be on its way.
    fn start_added(&mut self, id: &str, effects: &mut Vec<Effect>) {
        let adding = |r: &Registration| r.adding;
        if let Some(edit) = self
            .nodes
            .get(id)
            .and_then(Node::registration)
            .and_then(adding)
        {
            self.begin_add(id, edit);
        }
        if let Some(r) = self.nodes.get_mut(id).and_then(Node::registration_mut) {
            r.route = Route::Published;
            if r.add_saved {
                effects.extend(self.decide(id));
            }
        }
    }

    /// A new decision for a job: its settings and whether it is enabled.
    pub(crate) fn decide(&mut self, id: &str) -> Option<Effect> {
        let r = self.nodes.get(id)?.registration()?;
        self.send_decision(id, r.route == Route::ViaTemplate, None)
    }

    /// The decision that has no answer, once more: the same revision, so that the plugin does not do it twice.
    pub(crate) fn repeat_decision(&mut self, id: &str) -> Option<Effect> {
        let r = self.nodes.get(id)?.registration()?;
        // it goes where it went, although the job may have been published since
        let via_template = r.route == Route::ViaTemplate || r.was_decided_via_template();
        self.send_decision(id, via_template, Some(r.revision))
    }

    fn send_decision(
        &mut self,
        id: &str,
        via_template: bool,
        repeated: Option<Revision>,
    ) -> Option<Effect> {
        let node = self.nodes.get(id)?;
        let r = node.registration()?;
        let route_id = if via_template { template_of(id)? } else { id };
        let route = self.nodes.get(route_id)?;
        let announced = route.registration().filter(|r| r.is_announced())?;
        if !r.is_of(self.template_binding(id)) {
            return None;
        }
        let choice = self.choose(id, node, r);
        let mut command = format!("config {route_id} restore {}", announced.generation);
        let owner = route.owner.clone();
        let source = node.saved.source.clone();
        let reports = node.reports;

        let (new, delivery) = self.next_delivery();
        let until = self.now() + REPLAY_TIMEOUT;
        let revision = repeated.unwrap_or(new);
        let r = self.nodes.get_mut(id)?.registration_mut()?;
        r.revision = revision;
        r.delivery = Some(delivery);
        r.deadline = Some(until);
        r.stage = Stage::Pending;
        r.policy_pending = false;

        let _ = write!(
            command,
            " {revision} {} {}",
            choice.policy, choice.selection
        );
        if via_template {
            r.generation = offered(revision);
            let name = id.rsplit_once(':').map_or(id, |(_, name)| name);
            let _ = write!(command, " {name}");
        }
        Some(Effect {
            owner,
            id: route_id.to_string(),
            action: None,
            name: None,
            command,
            payload: choice.payload,
            source,
            reply_to: ReplyTo::Restore(Delivery {
                id: id.to_string(),
                revision,
                delivery,
                reports,
                about: choice.about,
            }),
        })
    }

    /// What a decision says.
    fn choose(&self, id: &str, node: &Node, r: &Registration) -> Choice {
        let parent = self.parent_of(id);
        let unknown = self.files.is_unsafe(id)
            || parent.is_some() && template_of(id).is_some_and(|t| self.files.is_unsafe(t));
        let disabled = node.saved.user_disabled
            || r.disable_requested
            || parent.is_some_and(|p| p.saved.user_disabled);
        let saved = !r.add_saved && node.has_replacement();
        let payload = node.saved.payload.clone().filter(|p| !p.is_empty());
        let usable = |p: &[u8]| validate_payload(p).is_ok();
        let blocked = unknown
            || node.saved.invalid_payload
            || saved && !payload.as_deref().is_some_and(usable);
        Choice {
            policy: match (unknown, disabled) {
                (true, _) => "unknown",
                (false, true) => "disabled",
                (false, false) => "enabled",
            },
            selection: if blocked {
                "blocked"
            } else if saved {
                "saved"
            } else if r.add_saved || r.route == Route::Hidden {
                "current"
            } else {
                "file"
            },
            payload: payload.filter(|_| saved && !blocked),
            about: if blocked {
                About::Blocked
            } else {
                About::Decision
            },
        }
    }

    /// Tells a job what a change of policy of its template, or of itself, means for it.
    pub(crate) fn apply_policy(&mut self, id: &str, cmd: Action) -> Option<Effect> {
        let node = self.nodes.get(id)?;
        let parent = self.parent_of(id)?;
        let r = node.registration()?;
        if r.parent != parent.binding() || matches!(r.stage, Stage::Adding | Stage::Removed) {
            return None;
        }
        let edits = |action| r.edit.is_some_and(|e| e.action == action);
        let parent_disabled = parent.saved.user_disabled;
        let disabled = node.saved.user_disabled || parent_disabled || edits(Action::Disable);
        // a corrective Update can be running in the plugin before its answer is here
        let stops_repair = disabled && edits(Action::Update) && r.route == Route::Published;
        let settled = r.stage == Stage::Adopted && r.route == Route::Published;
        if !settled && !stops_repair {
            return if cmd == Action::Restart {
                None
            } else {
                self.decide(id)
            };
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
        let reports = node.reports;

        let (revision, delivery) = self.next_delivery();
        let until = self.now() + REPLAY_TIMEOUT;
        let r = self.nodes.get_mut(id)?.registration_mut()?;
        r.revision = revision;
        r.delivery = Some(delivery);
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
                reports,
                about: About::Policy,
            }),
        })
    }

    /// What a Disable sends while the job has not taken its settings yet: the settings, disabled.
    pub(crate) fn decide_disabled(&mut self, id: &str) -> Option<Effect> {
        self.nodes
            .get_mut(id)?
            .registration_mut()?
            .disable_requested = true;
        self.decide(id)
    }

    /// The plugin asks again about a saved job that had to wait.
    pub(crate) fn resume_child(
        &mut self,
        id: &str,
        generation: &str,
        revision: Revision,
    ) -> Option<Effect> {
        let node = self.nodes.get(id)?;
        let r = node.registration()?;
        let parent = self.parent_of(id)?.registration()?;
        let waits = r.route == Route::ViaTemplate && r.parent == Some(parent.binding);
        if !waits
            || parent.generation != generation
            || r.revision != revision
            || !node.has_replacement()
        {
            return None;
        }
        self.decide(id)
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
            match cmd {
                Some(cmd) => effects.extend(self.apply_policy(&id, cmd)),
                None => effects.extend(self.restore_child(&id)),
            }
        }
    }

    /// Offers a job that a user saved to its template.
    pub(crate) fn restore_child(&mut self, id: &str) -> Option<Effect> {
        let parent = self.template_binding(id)?;
        if self.retire_private_child(id, Some(parent)) {
            return None;
        }
        let binding = self.next_binding();
        let node = self.nodes.get_mut(id)?;
        let offered = node.registration().and_then(|r| r.parent) == Some(parent);
        if !node.has_replacement() || offered {
            return None;
        }
        node.protocol = Protocol::Restore(Registration::offered(binding, parent));
        node.let_go = false;
        self.decide(id)
    }

    /// Answers to what a replaced template reserved will not come. True when the node is gone.
    pub(crate) fn retire_private_child(&mut self, id: &str, parent: Option<Binding>) -> bool {
        let Some(node) = self.nodes.get(id) else {
            return true;
        };
        let private = node.is_abandoned()
            || node
                .registration()
                .is_some_and(|r| r.route == Route::Hidden || r.stage == Stage::Adding);
        if !private || node.registration().is_some_and(|r| r.parent == parent) {
            return false;
        }
        let keep = node.saved.saves != 0 || self.files.is_present(id);
        self.unlist(id);
        if !keep {
            self.discard(id);
            return true;
        }
        if let Some(node) = self.nodes.get_mut(id) {
            node.let_go = true;
            node.protocol = Protocol::Withdrawn;
        }
        false
    }

    pub(crate) fn delivered(&mut self, d: &Delivery, code: u16) {
        let parent = self.template_binding(&d.id);
        let Some(node) = self.nodes.get_mut(&d.id) else {
            return;
        };
        let replacement = node.has_replacement();
        let Some(r) = node.registration_mut() else {
            return;
        };
        // it is no answer to what is open now
        if r.stage == Stage::Removed
            || r.revision != d.revision
            || r.delivery != Some(d.delivery)
            || !r.is_of(parent)
        {
            return;
        }
        // one that was offered through its template must also be published in time
        if r.is_announced() {
            r.deadline = None;
        }
        if d.about == About::Policy {
            r.policy_pending = !is_success(code);
            if r.policy_pending {
                node.current.status = Status::Incomplete;
            }
        } else if d.about == About::Decision && matches!(code, ACCEPTED | ACCEPTED_DISABLED) {
            r.stage = Stage::Adopted;
            node.plugin_rejected = false;
            node.saved.status = status_of(code);
            if node.reports == d.reports {
                node.current.status = node.saved.status;
            }
        } else if code == UNPROCESSABLE {
            r.stage = Stage::Blocked;
            node.plugin_rejected = true;
            node.current.status = Status::Failed;
            if node.kind == ConfigType::Job && replacement {
                node.cmds = Cmds(node.cmds.0 | Cmds::REMOVE.0);
            }
        } else {
            r.stage = Stage::Uncertain;
            node.current.status = Status::Incomplete;
        }
    }
}
