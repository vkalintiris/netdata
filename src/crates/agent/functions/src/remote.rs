// SPDX-License-Identifier: GPL-3.0-or-later
//! The provider of a plugin or a child: both receive calls and return results over the plugins protocol.

use std::collections::HashMap;
use std::sync::Mutex;

use nd_plugin_proto::write;
use uuid::Uuid;

use crate::provider::{Invocation, Provider, Responder};
use crate::reply::{Reply, status};
use crate::sync::lock;

/// The way to a plugin or a child.
pub trait Link: Send + Sync + 'static {
    /// Queues one whole message without blocking. `false` when it cannot be sent.
    fn send(&self, message: Vec<u8>) -> bool;

    /// A child without the progress capability does not get `FUNCTION_PROGRESS`.
    fn supports_progress(&self) -> bool {
        true
    }
}

/// One connection to a plugin or a child. Register its functions with it, hand it the results that arrive, and
/// [`Remote::close`] it when the connection ends.
pub struct Remote<L> {
    link: L,
    /// The calls that wait for a result; `None` once closed.
    pending: Mutex<Option<HashMap<Uuid, Responder>>>,
}

impl<L: Link> Remote<L> {
    pub fn new(link: L) -> Self {
        Self {
            link,
            pending: Mutex::new(Some(HashMap::new())),
        }
    }

    pub fn link(&self) -> &L {
        &self.link
    }

    /// A whole result arrived. `false`: no call waits for it.
    pub fn result(&self, transaction: Uuid, reply: Reply) -> bool {
        match self.take(transaction) {
            Some(responder) => {
                responder.respond(reply);
                true
            }
            None => false,
        }
    }

    /// `FUNCTION_PROGRESS` arrived. `false`: no call waits for it.
    pub fn progress_report(&self, transaction: Uuid, done: u64, all: u64) -> bool {
        let pending = lock(&self.pending);
        let responder = pending.as_ref().and_then(|p| p.get(&transaction));
        responder.map(|r| r.progress(done, all)).is_some()
    }

    /// The connection ended: its functions become unavailable and the calls that wait end with 503.
    pub fn close(&self) {
        let dropped = lock(&self.pending).take();
        drop(dropped);
    }

    fn take(&self, transaction: Uuid) -> Option<Responder> {
        lock(&self.pending).as_mut()?.remove(&transaction)
    }

    fn is_pending(&self, transaction: Uuid) -> bool {
        let pending = lock(&self.pending);
        pending
            .as_ref()
            .is_some_and(|p| p.contains_key(&transaction))
    }
}

impl<L: Link> Provider for Remote<L> {
    fn start(&self, call: Invocation, responder: Responder) {
        let transaction = call.transaction;
        // a responder may run code when it is answered or dropped, so not under the lock
        let (replaced, refused) = match lock(&self.pending).as_mut() {
            Some(pending) => (pending.insert(transaction, responder), None),
            None => (None, Some(responder)),
        };
        drop(replaced);
        if let Some(responder) = refused {
            responder.respond(Reply::error(
                status::SERVICE_UNAVAILABLE,
                "The plugin that offered this function is not available.",
            ));
            return;
        }

        let mut message = Vec::new();
        call.write_call(&mut message);
        if !self.link.send(message)
            && let Some(responder) = self.take(transaction)
        {
            // the link says why, not for each call
            tracing::debug!(command = %call.command, "FUNCTION: failed to send it to the plugin");
            responder.respond(Reply::error(
                status::SERVICE_UNAVAILABLE,
                "Failed to send this request to the plugin that offered it.",
            ));
        }
    }

    fn cancel(&self, transaction: Uuid) {
        if self.take(transaction).is_some() {
            let mut message = Vec::new();
            write::call_cancel(&mut message, transaction.simple().to_string().as_bytes());
            self.link.send(message);
        }
    }

    fn progress(&self, transaction: Uuid) {
        if self.link.supports_progress() && self.is_pending(transaction) {
            let mut message = Vec::new();
            write::call_progress(&mut message, transaction.simple().to_string().as_bytes());
            self.link.send(message);
        }
    }

    fn is_available(&self) -> bool {
        lock(&self.pending).is_some()
    }

    fn needs_valid_payload(&self) -> bool {
        true
    }
}
