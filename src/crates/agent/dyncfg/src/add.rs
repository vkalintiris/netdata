// SPDX-License-Identifier: GPL-3.0-or-later
//! The job that a user adds to a template, from the command until its file is saved.

use nd_functions::{Reply, status};
use nd_plugin_proto::dyncfg::{Cmds, ConfigType, SourceType, Status};

use crate::audit::Logged;
use crate::call::{Asked, Pending, Step};
use crate::daemon::message;
use crate::node::{Current, Node, Protocol, Saved, is_success};
use crate::registration::{Edit, Registration};
use crate::service::{Effect, State};

impl State {
    /// Keeps a new job under the daemon's control until the plugin has validated it.
    pub(crate) fn reserve_add(
        &mut self,
        template: &str,
        child: &str,
        source: &str,
        edit: Edit,
    ) -> bool {
        if let Some(job) = self.nodes.get_mut(child) {
            let Some(r) = job.registration_mut() else {
                return false;
            };
            r.adding = Some(edit);
            return true;
        }
        if !self.create_job(template, child, source) {
            return false;
        }
        self.begin_add(child, edit);
        true
    }

    /// The registration of a job that a user adds, which the plugin will confirm with an `added`.
    pub(crate) fn begin_add(&mut self, id: &str, edit: Edit) {
        let binding = self.next_binding();
        let parent = self.template_binding(id);
        if let Some(node) = self.nodes.get_mut(id) {
            node.protocol = Protocol::Restore(Registration::adding(binding, parent, edit));
        }
    }

    /// The node of a job that a user added, before its plugin registers it.
    pub(crate) fn create_job(&mut self, template: &str, id: &str, source: &str) -> bool {
        let Some(parent) = self.nodes.get(template) else {
            return false;
        };
        let added = Cmds::GET.0
            | Cmds::UPDATE.0
            | Cmds::TEST.0
            | Cmds::ENABLE.0
            | Cmds::DISABLE.0
            | Cmds::REMOVE.0;
        let now = nd_base::now_us();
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
            protocol: Protocol::Plain,
        };
        self.merge(id, node, false);
        true
    }

    /// The node of a job that an accepted Add made, while it is still the one of that command.
    fn added_job(&mut self, id: &str, asked: Asked) -> Option<&mut Node> {
        self.nodes.get_mut(id).filter(|job| {
            job.registration()
                .is_some_and(|r| r.parent == Some(asked.binding) && r.revision == asked.revision)
        })
    }

    pub(crate) fn complete_add(
        &mut self,
        reply: Reply,
        pending: Pending,
        effects: &mut Vec<Effect>,
    ) -> Step {
        let refuse = |text| Step::Answer(message(status::SERVICE_UNAVAILABLE, text));
        let Some(child) = pending.child.clone() else {
            return Step::Answer(reply);
        };
        let asked = pending.asked;
        if let Some(asked) = asked {
            match self.settle_add(&child, asked, is_success(reply.status)) {
                Ok(true) => {}
                Ok(false) => return Step::Answer(reply),
                Err(reason) => return refuse(reason),
            }
        } else if !is_success(reply.status) {
            return Step::Answer(reply);
        } else if !self.create_job(&pending.id, &child, &pending.source) {
            return refuse("job unavailable");
        }

        let kind = self
            .nodes
            .get(&pending.id)
            .map_or_else(Default::default, |n| n.kind);
        let logged = Logged::of(kind, &pending);
        let reports = self.nodes.get(&child).map(|n| n.reports);
        let of = child.clone();
        self.save_change(
            &child,
            reply.status,
            &pending,
            effects,
            move |state, stored, effects| {
                if !stored {
                    if let Some(job) = state.nodes.get_mut(&of)
                        && Some(job.reports) == reports
                    {
                        job.current.status = Status::Incomplete;
                    }
                    return message(500, "could not save the new job");
                }
                // not when the template was registered again: then the job is restored as any saved one
                if let Some(asked) = asked
                    && let Some(r) = state.added_job(&of, asked).and_then(Node::registration_mut)
                {
                    r.add_saved = true;
                    if r.is_announced() {
                        effects.extend(state.decide(&of));
                    }
                }
                logged.log(&reply);
                reply
            },
        )
    }

    /// What the plugin said to an Add. `false` when it refused the job.
    fn settle_add(&mut self, id: &str, asked: Asked, accepted: bool) -> Result<bool, &'static str> {
        // the plugin has refused, or not yet announced, a job that takes the place of a hidden one
        if let Some(r) = self.nodes.get_mut(id).and_then(Node::registration_mut)
            && let Some(edit) = r.adding
            && edit.revision == asked.revision
        {
            if !accepted {
                r.adding = None;
                return Ok(false);
            }
            self.begin_add(id, edit);
        }
        let Some(job) = self.added_job(id, asked) else {
            return Err("job registration changed");
        };
        if accepted {
            return Ok(true);
        }
        if job.registration().is_some_and(Registration::is_announced) {
            job.current.status = Status::Incomplete;
        } else {
            self.discard(id);
        }
        Ok(false)
    }
}
