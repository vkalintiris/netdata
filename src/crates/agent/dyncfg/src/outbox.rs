// SPDX-License-Identifier: GPL-3.0-or-later
//! What a change of the configurations does outside this crate: it runs after the lock is released, in the order of
//! the changes, because it may call back.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, ThreadId};

use nd_functions::{Access, Definition, HostFunctions, Origin, Remover};

use crate::command::Method;
use crate::node::Owner;
use crate::service::lock;

pub(crate) enum Change {
    /// Registers a Function `config <id>`; the hooks of the host run.
    List {
        name: String,
        access: Access,
        method: Method,
    },
    /// Removes one; the hooks of the host run.
    Unlist(String),
    /// An owner that was let go: its drop may run code.
    Release { _owner: Owner },
}

/// The time a user command has, as C registers it.
const TIMEOUT_S: i32 = 120;

pub(crate) fn definition(name: &[u8], access: Access) -> Definition<'_> {
    Definition {
        name,
        help: b"Dynamic configuration",
        tags: b"config",
        timeout_s: TIMEOUT_S,
        priority: 1000,
        version: 0,
        access,
    }
}

impl Change {
    fn apply(self, functions: &HostFunctions) {
        match self {
            Self::List {
                name,
                access,
                method,
            } => {
                let definition = definition(name.as_bytes(), access);
                functions.register(Origin::Daemon, definition, Arc::new(method));
            }
            Self::Unlist(name) => {
                functions.unregister(name.as_bytes(), Remover::Daemon);
            }
            Self::Release { .. } => {}
        }
    }
}

#[derive(Default)]
struct Queue {
    changes: VecDeque<Change>,
    pushed: u64,
    applied: u64,
    /// The thread that applies them now.
    worker: Option<ThreadId>,
}

#[derive(Default)]
pub(crate) struct Outbox {
    queue: Mutex<Queue>,
    moved: Condvar,
}

/// Gives up the work, also when a hook panics.
struct Turn<'a>(&'a Outbox);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        lock(&self.0.queue).worker = None;
        self.0.moved.notify_all();
    }
}

impl Outbox {
    /// Call it under the lock of the state, which gives the order. The ticket is for [`Self::deliver`].
    pub(crate) fn push(&self, changes: Vec<Change>) -> Option<u64> {
        if changes.is_empty() {
            return None;
        }
        let mut queue = lock(&self.queue);
        queue.pushed += changes.len() as u64;
        queue.changes.extend(changes);
        Some(queue.pushed)
    }

    /// Returns when the changes up to `ticket` are applied. A call from inside one of them returns at once: its
    /// changes follow when that one is done.
    pub(crate) fn deliver(&self, ticket: u64, functions: &HostFunctions) {
        let me = thread::current().id();
        let mut queue = lock(&self.queue);
        loop {
            if queue.applied >= ticket || queue.worker == Some(me) {
                return;
            }
            if queue.worker.is_none() {
                break;
            }
            queue = self
                .moved
                .wait(queue)
                .unwrap_or_else(PoisonError::into_inner);
        }
        queue.worker = Some(me);
        drop(queue);
        let _turn = Turn(self);
        loop {
            // the guard is gone before the change runs
            let next = lock(&self.queue).changes.pop_front();
            let Some(change) = next else {
                break;
            };
            change.apply(functions);
            lock(&self.queue).applied += 1;
            self.moved.notify_all();
        }
    }
}
