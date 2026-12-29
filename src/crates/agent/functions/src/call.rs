// SPDX-License-Identifier: GPL-3.0-or-later
//! The calls in progress.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nd_plugin_proto::DEFERRED_MAX;
use nd_plugin_proto::command::Access;
use tokio::sync::{oneshot, watch};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::provider::{Answer, Invocation, Provider, Responder};
use crate::registry::{HostFunctions, HostHooks, sanitize, sanitize_command};
use crate::reply::{Reply, status};
use crate::sync::lock;
use crate::validate_payload;

/// Time given past the deadline, so that a provider that gives up at the deadline can still say so.
const GRACE: Duration = Duration::from_secs(1);
/// The time a call has at least after somebody asked for its progress.
const PROGRESS_EXTENSION: Duration = Duration::from_secs(10);
/// How often [`gone_when`] asks.
const GONE_POLL: Duration = Duration::from_millis(10);

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub calls: usize,
    pub functions_per_host: usize,
    /// Bytes of the payload of a call.
    pub payload: usize,
    /// Bytes of the body of a reply.
    pub result: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            calls: 10_000,
            functions_per_host: 10_000,
            payload: DEFERRED_MAX,
            result: DEFERRED_MAX,
        }
    }
}

/// One call, as its caller asks for it.
#[derive(Clone, Debug, Default)]
pub struct Request<'a> {
    /// The name of the function and its arguments.
    pub command: &'a [u8],
    /// Who calls, for the logs.
    pub source: &'a [u8],
    pub access: Access,
    /// Zero or less means the function's own timeout.
    pub timeout_s: i32,
    /// Restricted functions are for trusted callers: a parent, the daemon.
    pub allow_restricted: bool,
    /// `None` makes a new one.
    pub transaction: Option<Uuid>,
    pub payload: Option<Vec<u8>>,
}

/// Whoever waits for a call. `()` waits to the end and ignores progress; a [`CancellationToken`] gives up when it
/// is cancelled. Dropping the future of the call gives up too.
pub trait Caller: Send + Sync {
    fn progress(&self, _done: u64, _all: u64) {}

    /// Resolves when the caller no longer wants the answer.
    fn gone(&self) -> impl Future<Output = ()> + Send {
        std::future::pending()
    }
}

impl Caller for () {}

impl Caller for CancellationToken {
    async fn gone(&self) {
        self.cancelled().await;
    }
}

/// For a [`Caller::gone`] that can only be polled, like a closed client connection.
pub async fn gone_when(gone: impl Fn() -> bool + Send) {
    while !gone() {
        tokio::time::sleep(GONE_POLL).await;
    }
}

/// A transaction as the protocols and APIs write it, with or without hyphens.
pub fn parse_transaction(text: &[u8]) -> Option<Uuid> {
    nd_text::uuid::parse(text).map(Uuid::from_bytes)
}

struct Running {
    cancel: CancellationToken,
    deadline: Instant,
    provider: Arc<dyn Provider>,
}

/// The Functions of one daemon.
#[derive(Default)]
pub struct Functions {
    limits: Limits,
    running: Mutex<HashMap<Uuid, Running>>,
    shutdown: CancellationToken,
}

/// Takes a call out of the table however it ends, including a dropped future.
struct Slot<'a> {
    functions: &'a Functions,
    transaction: Uuid,
    provider: Arc<dyn Provider>,
    cancel: CancellationToken,
    answered: bool,
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        if !self.answered {
            self.cancel.cancel();
            // before the transaction is free for another call
            if self.provider.is_available() {
                self.provider.cancel(self.transaction);
            }
        }
        lock(&self.functions.running).remove(&self.transaction);
    }
}

impl Functions {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            ..Self::default()
        }
    }

    /// The registry of a new host.
    pub fn host(&self, hooks: impl HostHooks) -> Arc<HostFunctions> {
        Arc::new(HostFunctions::new(
            Box::new(hooks),
            self.limits.functions_per_host,
        ))
    }

    /// Ends every call with 503 and refuses new ones.
    pub fn shutdown(&self) {
        self.shutdown.cancel();
    }

    pub fn running(&self) -> usize {
        lock(&self.running).len()
    }

    /// Gives up a call on behalf of its caller. `false` when it is not running.
    pub fn cancel(&self, transaction: Uuid) -> bool {
        let token = lock(&self.running)
            .get(&transaction)
            .map(|r| r.cancel.clone());
        token.map(|t| t.cancel()).is_some()
    }

    /// Somebody asks how far a call is: its provider is asked, and it gets more time. `false` when it is not
    /// running.
    pub fn request_progress(&self, transaction: Uuid) -> bool {
        let provider = lock(&self.running)
            .get(&transaction)
            .map(|call| call.provider.clone());
        let Some(provider) = provider else {
            return false;
        };
        // providers are asked without the lock: they may call back
        if !provider.is_available() {
            return true;
        }
        if let Some(call) = lock(&self.running).get_mut(&transaction) {
            call.deadline = call.deadline.max(Instant::now() + PROGRESS_EXTENSION);
        }
        provider.progress(transaction);
        true
    }

    fn deadline(&self, transaction: Uuid) -> Option<Instant> {
        lock(&self.running).get(&transaction).map(|r| r.deadline)
    }

    /// Runs a function of `host` and waits for the one answer.
    pub async fn call<C: Caller>(
        &self,
        host: &HostFunctions,
        request: Request<'_>,
        caller: &C,
    ) -> Reply {
        if self.shutdown.is_cancelled() {
            return shutting_down();
        }
        let command = sanitize_command(request.command);
        let method = match host.resolve(&command, request.access, request.allow_restricted) {
            Ok(method) => method,
            Err(reply) => return reply,
        };
        let provider = method.provider;

        let payload = request.payload.filter(|p| !p.is_empty());
        if let Some(payload) = &payload {
            if payload.len() > self.limits.payload {
                return Reply::error(status::TOO_LARGE, "The request payload is too big.");
            }
            if provider.needs_valid_payload()
                && let Err(reason) = validate_payload(payload)
            {
                tracing::warn!(%command, "FUNCTION: refusing the payload: {reason}");
                return Reply::error(status::BAD_REQUEST, &reason);
            }
        }

        let timeout_s = match request.timeout_s {
            t if t > 0 => t,
            _ => method.function.timeout_s.max(0),
        };
        let transaction = request.transaction.unwrap_or_else(Uuid::new_v4);
        let cancel = self.shutdown.child_token();
        {
            let mut running = lock(&self.running);
            let full = running.len() >= self.limits.calls;
            match running.entry(transaction) {
                Entry::Occupied(_) => {
                    tracing::info!(%command, %transaction, "FUNCTION: duplicate transaction");
                    return Reply::error(status::BAD_REQUEST, "Duplicate transaction.");
                }
                Entry::Vacant(_) if full => {
                    return Reply::error(
                        status::SERVICE_UNAVAILABLE,
                        "Too many functions are running.",
                    );
                }
                Entry::Vacant(slot) => slot.insert(Running {
                    cancel: cancel.clone(),
                    deadline: Instant::now() + Duration::from_secs(timeout_s as u64),
                    provider: provider.clone(),
                }),
            };
        }
        let mut slot = Slot {
            functions: self,
            transaction,
            provider: provider.clone(),
            cancel: cancel.clone(),
            answered: false,
        };

        let (reply_tx, mut reply_rx) = oneshot::channel();
        let (progress_tx, mut progress_rx) = watch::channel((0, 0));
        let timed = provider.has_deadline();
        provider.start(
            Invocation {
                transaction,
                command,
                access: request.access,
                source: sanitize(request.source),
                payload: payload.map(Arc::from),
                timeout_s,
                cancelled: cancel.clone(),
            },
            Responder {
                reply: Answer::Call(reply_tx),
                progress: progress_tx,
            },
        );

        let gone = caller.gone();
        tokio::pin!(gone);
        let mut reporting = true;
        let mut reported = (0, 0);
        let reply = loop {
            let deadline = self.deadline(transaction).unwrap_or_else(Instant::now);
            // in this order: an answer that is there wins over everything else
            tokio::select! {
                biased;
                answer = &mut reply_rx => {
                    slot.answered = true;
                    report(caller, &mut progress_rx, &mut reported);
                    break answer.unwrap_or_else(|_| {
                        Reply::error(
                            status::SERVICE_UNAVAILABLE,
                            "The plugin that was servicing this request, exited before responding.",
                        )
                    });
                }
                () = cancel.cancelled() => {
                    break if self.shutdown.is_cancelled() {
                        shutting_down()
                    } else {
                        cancelled()
                    };
                }
                () = &mut gone => break cancelled(),
                changed = progress_rx.changed(), if reporting => match changed {
                    Ok(()) => report(caller, &mut progress_rx, &mut reported),
                    Err(_) => reporting = false,
                },
                () = tokio::time::sleep_until(deadline + GRACE), if timed => {
                    // progress may have moved the deadline while we slept
                    if self.deadline(transaction).is_none_or(|d| d + GRACE <= Instant::now()) {
                        break Reply::error(
                            status::GATEWAY_TIMEOUT,
                            "Timeout while waiting for a response from the plugin that serves this features",
                        );
                    }
                }
            }
        };
        drop(slot);

        if reply.body.len() > self.limits.result {
            return Reply::error(
                status::TOO_LARGE,
                "The response of this function is too big.",
            );
        }
        reply
    }
}

/// Passes on the latest numbers, once.
fn report(
    caller: &impl Caller,
    progress: &mut watch::Receiver<(u64, u64)>,
    reported: &mut (u64, u64),
) {
    let latest = *progress.borrow_and_update();
    if latest != *reported {
        *reported = latest;
        caller.progress(latest.0, latest.1);
    }
}

fn cancelled() -> Reply {
    Reply::error(status::CLIENT_CLOSED_REQUEST, "Request cancelled")
}

fn shutting_down() -> Reply {
    Reply::error(status::SERVICE_UNAVAILABLE, "Service is shutting down.")
}
