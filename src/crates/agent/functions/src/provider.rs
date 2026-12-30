// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;

use nd_plugin_proto::command::Access;
use nd_plugin_proto::write::{self, FunctionCall};
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::reply::{Reply, status};

/// Whoever runs the calls of the functions it registered.
///
/// No method may block: a provider queues or spawns its work and returns.
pub trait Provider: Send + Sync + 'static {
    /// Starts a call. The answer goes to `responder`; dropping it says that there will be none.
    fn start(&self, call: Invocation, responder: Responder);

    /// The call ended without the provider's answer: it may stop working on it.
    fn cancel(&self, _transaction: Uuid) {}

    /// Somebody still waits, and asks how far the call is.
    fn progress(&self, _transaction: Uuid) {}

    /// The functions of an unavailable provider cannot be called and are not listed.
    fn is_available(&self) -> bool {
        true
    }

    /// Whether its calls time out.
    fn has_deadline(&self) -> bool {
        true
    }

    /// Whether the payload has to pass [`crate::validate_payload`] to reach it.
    fn needs_valid_payload(&self) -> bool {
        false
    }
}

/// A call as its provider sees it.
#[derive(Clone, Debug)]
pub struct Invocation {
    pub transaction: Uuid,
    /// The whole command: the name of the function and its arguments.
    pub command: String,
    pub access: Access,
    /// Who calls, for the logs.
    pub source: String,
    pub payload: Option<Arc<[u8]>>,
    /// The time the call has, in seconds, when it starts.
    pub timeout_s: i32,
    /// Cancelled when the call ends before an answer.
    pub cancelled: CancellationToken,
}

impl Invocation {
    /// Appends the `FUNCTION` or `FUNCTION_PAYLOAD` message that asks a plugin or a child for this call.
    pub(crate) fn write_call(&self, out: &mut Vec<u8>) {
        let transaction = self.transaction.simple().to_string();
        write::call_function(
            out,
            &FunctionCall {
                transaction: transaction.as_bytes(),
                timeout_s: self.timeout_s,
                function: self.command.as_bytes(),
                access: self.access,
                source: self.source.as_bytes(),
            },
            self.payload.as_deref().map(|p| ("application/json", p)),
        );
    }
}

pub(crate) enum Answer {
    /// The caller that waits.
    Call(oneshot::Sender<Reply>),
    Hook(Hook),
}

type Then = Box<dyn FnOnce(Option<Reply>) + Send>;

/// Runs its function once, also when it is dropped unanswered.
pub(crate) struct Hook(Option<Then>);

impl Hook {
    fn run(&mut self, reply: Option<Reply>) {
        if let Some(then) = self.0.take() {
            then(reply);
        }
    }
}

impl Drop for Hook {
    fn drop(&mut self) {
        self.run(None);
    }
}

impl std::fmt::Debug for Answer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Call(_) => "Call",
            Self::Hook(_) => "Hook",
        })
    }
}

/// The place for the one answer of a call.
#[derive(Debug)]
pub struct Responder {
    pub(crate) reply: Answer,
    pub(crate) progress: watch::Sender<(u64, u64)>,
}

impl Responder {
    /// A responder whose answer goes to `then`, on the thread that answers and before anything that thread does
    /// next. `None`: it was dropped, there is no answer. It reports progress to nobody.
    pub fn new(then: impl FnOnce(Option<Reply>) + Send + 'static) -> Self {
        let (progress, _) = watch::channel((0, 0));
        Self {
            reply: Answer::Hook(Hook(Some(Box::new(then)))),
            progress,
        }
    }

    /// For a provider that hands a call on and has to see the answer first: a responder whose answer goes to
    /// `then` with this one, as [`Responder::new`] does. Progress reported to it reaches this call.
    pub fn intercept(
        self,
        then: impl FnOnce(Option<Reply>, Responder) + Send + 'static,
    ) -> Responder {
        let progress = self.progress.clone();
        Responder {
            progress,
            ..Responder::new(move |reply| then(reply, self))
        }
    }

    /// Ignored when the call has already ended.
    pub fn respond(self, reply: Reply) {
        match self.reply {
            Answer::Call(call) => drop(call.send(reply)),
            Answer::Hook(mut hook) => hook.run(Some(reply)),
        }
    }

    /// Reports how much is done. A zero keeps the earlier number.
    pub fn progress(&self, done: u64, all: u64) {
        self.progress.send_modify(|latest| {
            if done != 0 {
                latest.0 = done;
            }
            if all != 0 {
                latest.1 = all;
            }
        });
    }
}

struct Local<F>(Arc<F>);

impl<F: Fn(&Invocation) -> Reply + Send + Sync + 'static> Provider for Local<F> {
    fn start(&self, call: Invocation, responder: Responder) {
        let run = self.0.clone();
        tokio::task::spawn_blocking(move || {
            let reply = if call.cancelled.is_cancelled() {
                Reply::error(status::CLIENT_CLOSED_REQUEST, "Request cancelled")
            } else {
                run(&call)
            };
            responder.respond(reply);
        });
    }

    fn has_deadline(&self) -> bool {
        false
    }
}

/// A provider for functions that the daemon computes itself, on a blocking thread and without a timeout.
pub fn local<F>(run: F) -> Arc<dyn Provider>
where
    F: Fn(&Invocation) -> Reply + Send + Sync + 'static,
{
    Arc::new(Local(Arc::new(run)))
}
