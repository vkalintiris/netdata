// SPDX-License-Identifier: GPL-3.0-or-later
//! A call of the Function `config` from its start to its answer: what is decided under the lock is a [`Step`].

use std::sync::{Arc, Weak};

use nd_base::lock;
use nd_functions::{Invocation, Provider, Reply, Responder, status, validate_payload};
use nd_text::JsonWriter;
use uuid::Uuid;

use crate::daemon::{Request, message};
use crate::files::FileOp;
use crate::node::{Action, Owner, is_success};
use crate::registration::{Binding, Revision};
use crate::service::{DynCfg, Effect, State};
use crate::tree;
use crate::writer::attempt;

/// The registration and the revision of a command in the restore protocol: an answer that comes after a newer one
/// changes nothing.
#[derive(Clone, Copy)]
pub(crate) struct Asked {
    pub(crate) binding: Binding,
    pub(crate) revision: Revision,
}

/// A user's command that the owner is asked to run, and what has to happen with its answer.
pub(crate) struct Pending {
    pub(crate) id: String,
    /// The job that an `add` makes.
    pub(crate) child: Option<String>,
    pub(crate) action: Action,
    pub(crate) name: Option<String>,
    pub(crate) command: String,
    pub(crate) source: String,
    pub(crate) payload: Option<Arc<[u8]>>,
    pub(crate) transaction: Uuid,
    /// `None` without the restore protocol.
    pub(crate) asked: Option<Asked>,
    /// What the configuration had reported when it was sent: a later report is newer than the answer.
    pub(crate) reports: u64,
    /// A Disable that was sent as a decision, with the settings.
    pub(crate) as_decision: bool,
}

pub(crate) struct Forward {
    pub(crate) owner: Owner,
    /// The configuration of the owner that gets it.
    pub(crate) route: String,
    pub(crate) command: String,
    pub(crate) payload: Option<Arc<[u8]>>,
    pub(crate) pending: Pending,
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
pub(crate) type Then = Box<dyn FnOnce(&mut State, bool, &mut Vec<Effect>) -> Reply + Send>;

/// The step of a command that had to wait for another.
pub(crate) type Turn = Box<dyn FnOnce(&mut State, &mut Vec<Effect>) -> Step + Send>;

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
            let reply = Reply::error(status::BAD_REQUEST, &reason);
            return self.finish(pending, reply, responder);
        }
        let transaction = call.transaction;
        lock(&self.in_flight).insert(transaction, provider.clone());
        let dyncfg = self.clone();
        let inner = responder.intercept(move |reply, responder| {
            let reply = reply.unwrap_or_else(|| {
                Reply::error(
                    status::SERVICE_UNAVAILABLE,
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
                    let text = "registration changed";
                    return Step::Answer(message(status::SERVICE_UNAVAILABLE, text));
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
