// SPDX-License-Identifier: GPL-3.0-or-later
//! Keeps the database and Cloud in step with the contexts.
//!
//! Cloud asks with a checkpoint whether its copy is right, and compares one hash for all contexts of a host. When it differs
//! it gets a snapshot. From then on it gets the changes.

use std::sync::Arc;

use nd_base::Seconds;

use crate::{Context, ContextRecord, Host, LiveChart, context::Publication, host::Recheck};

/// Messages of one host in one tick. The rest goes with the next ones.
const MAX_UPDATES: usize = 5000;

/// Whether there is somebody to tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cloud {
    /// The agent does not belong to a space. Changes go to the database only.
    Unclaimed,
    /// Changes wait, as versions that Cloud was never told would make it miss them.
    Offline,
    Online,
}

#[derive(Default)]
pub(crate) struct Subscription {
    streaming: bool,
    /// The hash that Cloud has.
    checkpoint: Option<u64>,
    /// The request to read the retention again before a snapshot is made.
    check: Option<u64>,
    /// Counts what Cloud asked, so that an answer in progress does not undo a newer request.
    requests: u64,
}

impl<L: LiveChart> Host<L> {
    /// Cloud wants the changes of this host, and has contexts with this hash. The next ticks answer; before a snapshot,
    /// [`work`](crate::Catalogue::work) reads the retention of the host again.
    pub fn checkpoint(&self, version_hash: u64) {
        let mut subscription = self.subscription.lock();
        subscription.checkpoint = Some(version_hash);
        subscription.requests += 1;
    }
    /// Cloud does not want the changes any more, or the connection was lost.
    pub fn stop_streaming(&self) {
        let mut subscription = self.subscription.lock();
        subscription.streaming = false;
        subscription.checkpoint = None;
        subscription.check = None;
        subscription.requests += 1;
    }
    /// What Cloud must have, if it is in step.
    pub fn version_hash(&self) -> u64 {
        let contexts = self.contexts.snapshot();
        contexts
            .iter()
            .fold(0, |hash, context| hash.wrapping_add(context.hash()))
    }

    pub(crate) fn publish(&self, now: Seconds, cloud: Cloud) {
        if !self.is_surveyed() {
            return;
        }
        if cloud != Cloud::Online {
            let mut subscription = self.subscription.lock();
            if subscription.streaming || subscription.checkpoint.is_some() {
                *subscription = Subscription {
                    requests: subscription.requests + 1,
                    ..Subscription::default()
                };
            }
        } else {
            self.answer_checkpoint(now);
        }
        let streaming = self.subscription.lock().streaming;
        if streaming || cloud == Cloud::Unclaimed {
            self.publish_due(now, streaming);
        }
    }

    fn answer_checkpoint(&self, now: Seconds) {
        let (theirs, request, check) = {
            let mut subscription = self.subscription.lock();
            let Some(theirs) = subscription.checkpoint else {
                return;
            };
            subscription.streaming = false;
            (theirs, subscription.requests, subscription.check)
        };
        if self.version_hash() != theirs {
            // A rotation that was not looked at yet, or nobody told of, must not make the snapshot wrong. That takes long
            // where there are many metrics, so other threads do it, and this one asks again with the next tick.
            let Some(check) = check else {
                let check = self.request_check(Recheck::All);
                let mut subscription = self.subscription.lock();
                if subscription.requests == request {
                    subscription.check = Some(check);
                }
                return;
            };
            if !self.is_checked(check) {
                return;
            }
            let mut records = Vec::new();
            for context in self.contexts.snapshot().iter() {
                if let Some(publication) = context.publish_now(now)
                    && self.store(context, &publication)
                {
                    records.push(publication.record);
                }
            }
            records.retain(|record| !record.deleted);
            self.backend()
                .send_snapshot(&self.guid, records, self.version_hash());
        }
        let mut subscription = self.subscription.lock();
        if subscription.requests == request {
            subscription.checkpoint = None;
            subscription.check = None;
            subscription.streaming = true;
        }
    }

    fn publish_due(&self, now: Seconds, send: bool) {
        let candidates = std::mem::take(&mut *self.unpublished.lock());
        let mut waiting = Vec::new();
        let mut updates: Vec<ContextRecord> = Vec::new();
        for (id, context) in candidates {
            let mut waits = updates.len() >= MAX_UPDATES;
            if !waits
                && let Some(publication) = context.publish_when_due(now, &mut waits)
                && self.store(&context, &publication)
                && send
            {
                updates.push(publication.record);
            }
            if waits {
                waiting.push((id, context));
            }
        }
        if !waiting.is_empty() {
            let mut unpublished = self.unpublished.lock();
            for (id, context) in waiting {
                unpublished.entry(id).or_insert(context);
            }
        }
        if !updates.is_empty() {
            self.backend()
                .send_updates(&self.guid, updates, self.version_hash());
        }
    }

    /// Returns whether Cloud may see it.
    fn store(&self, context: &Arc<Context<L>>, publication: &Publication) -> bool {
        if publication.removed {
            self.drop_context(context);
        } else if self.is_stored {
            self.backend()
                .store_context(&self.guid, &publication.record);
        }
        self.context_published();
        !publication.hidden
    }
}
