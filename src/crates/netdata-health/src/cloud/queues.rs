// SPDX-License-Identifier: GPL-3.0-or-later
//! The events on their way to Cloud. What waits and what is to be sent is in the database, see `netdata_database::health::queues`.

use std::sync::atomic::{AtomicI64, Ordering};

use netdata_agent::log::Priority;
use netdata_database::health::queues::{Noted, Sent};
use netdata_database::{Failure, meta};
use netdata_health_engine::cloud::delay;

use super::MOST_EVENTS;
use crate::entry::{self, Pinned, clock};

/// One that failed, or left an event, looks at the queue again after so many seconds.
const RETRY: i64 = 10;

/// How many batches of events are taken as sent at once.
const MOST_BATCHES: usize = 10;

pub(super) const REAP_AGE: u32 = 3600;
const REAP_MOST: u32 = 1000;
const REAP_EVERY: i64 = 3600;
const REAP_RETRY: i64 = 60;

/// Whose events a node passes on.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Which {
    All,
    OfAlertsD,
}

/// Stores an event with `store`, which gets the time at which Cloud hears of it, if the alert has not changed again until then, or
/// `None` if Cloud does not know the node. Returns whether it is stored.
pub(crate) fn store(
    node: Pinned<'_>,
    old_status: i32,
    status: i32,
    when: i64,
    store: impl FnOnce(Option<i64>) -> Result<(), Failure>,
) -> bool {
    let is_in_cloud = node.is_in_cloud();
    let due = is_in_cloud.then(|| when.saturating_add(delay(old_status, status)));
    let is_stored = store(due).is_ok();
    // also if it is not the latest event: then somebody looks once for nothing
    if let Some(due) = due.filter(|_| is_stored) {
        node.of.cloud.lower_due(due);
    }
    is_stored
}

/// Puts the events that are due into the queue to Cloud, if it does not know their status. Returns whether there were any.
pub(super) fn pass_on(node: Pinned<'_>, which: Which) -> bool {
    let now = clock();
    // before the queue is read: who queues an event from now on lowers it again
    if !node.of.cloud.take_due(now) {
        return false;
    }
    let only_copies = which == Which::OfAlertsD;
    let events = meta::of_agent().and_then(|it| it.due_events(node.id(), only_copies, now));
    let is_read = events.is_ok();
    let events = events.unwrap_or_default();

    let is_in_cloud = node.is_in_cloud();
    let (mut queued, mut kept) = (0, 0);
    for event in &events {
        let passed = meta::of_agent().and_then(|it| it.pass_on(node.id(), event, is_in_cloud, now));
        match passed {
            Ok(is_queued) => queued += usize::from(is_queued),
            Err(_) => kept += 1,
        }
    }
    if !events.is_empty() {
        let text = format!(
            " (N/A)]: Processed {} entries, queued {queued}, kept {kept}",
            events.len()
        );
        super::note(&[b"ACLK STA [", &node.name(), text.as_bytes()]);
    }

    // one that is still there is due, so the next call takes it
    let next = (is_read && kept == 0).then(|| next_due(node)).flatten();
    let retry = now.saturating_add(RETRY);
    node.of.cloud.lower_due(next.unwrap_or(retry));
    queued > 0
}

pub(super) fn submit_entry(node: Pinned<'_>, alert_row: i64, entry: i64) -> bool {
    let submitted =
        meta::of_agent().and_then(|it| it.submit_event(node.id(), alert_row, entry, clock()));
    submitted.is_ok()
}

/// The time at which the next event is due. `None` if the database did not say.
fn next_due(node: Pinned<'_>) -> Option<i64> {
    let next = meta::of_agent().and_then(|it| it.next_due_s(node.id()));
    super::pause();
    next.ok().map(|next| next.unwrap_or(i64::MAX))
}

/// Takes the events in the queue to Cloud as sent: nobody there wants them, or a snapshot follows, which has the last one of each
/// alert. Returns whether there may be more.
pub(super) fn take_as_sent(node: Pinned<'_>) -> bool {
    for _ in 0..MOST_BATCHES {
        match take_batch_as_sent(node) {
            Ok(true) => {}
            Ok(false) => return false,
            // not again at once
            Err(()) => return true,
        }
    }
    true
}

/// `Err` if an event is still there because it could not be noted: Cloud would never hear of it, and the sums would not differ.
fn take_batch_as_sent(node: Pinned<'_>) -> Result<bool, ()> {
    let mut events = Vec::new();
    // the log has what does not work
    let _ = meta::of_agent()
        .and_then(|it| it.submitted_events(node.id(), MOST_EVENTS, |sent, _| events.push(*sent)));
    let mut may_have_more = events.len() == MOST_EVENTS as usize;
    let mut are_noted = true;
    for event in events {
        match note_sent(node, &event) {
            Ok(noted) => may_have_more |= noted == Noted::Replaced,
            Err(_) => are_noted = false,
        }
    }
    are_noted.then_some(may_have_more).ok_or(())
}

/// Cloud has the event, or is taken to have it.
pub(super) fn note_sent(node: Pinned<'_>, event: &Sent) -> Result<Noted, Failure> {
    meta::of_agent()?.note_sent(node.id(), event, clock())
}

/// Makes what Cloud has equal to the last events of the alerts, for a snapshot.
pub(super) fn rebuild(node: Pinned<'_>) -> bool {
    let rebuilt = meta::of_agent().and_then(|it| it.rebuild_versions(node.id(), clock()));
    rebuilt.is_ok()
}

/// The sum of the versions that Cloud has, as far as we know.
pub(super) fn sum(id: &[u8; 16]) -> u64 {
    let sum = meta::of_agent().and_then(|it| it.sum_of_versions(id));
    sum.unwrap_or_default() as u64
}

/// Deletes what can never be sent, now and then.
pub(super) fn reap_sometimes() {
    static NEXT: AtomicI64 = AtomicI64::new(0);

    let now = clock();
    if now < NEXT.load(Ordering::Relaxed) {
        return;
    }
    let wait = match reap(REAP_AGE) {
        Some(_) => REAP_EVERY,
        None => REAP_RETRY,
    };
    NEXT.store(now.saturating_add(wait), Ordering::Relaxed);
}

/// How many events it deleted. `None` if it did not work.
pub(super) fn reap(age: u32) -> Option<usize> {
    let before = clock() - i64::from(age);
    let count = meta::of_agent().and_then(|it| it.delete_unsendable(before, REAP_MOST));
    if let Ok(count @ 1..) = count {
        let text = format!(
            "ACLK: reaped {count} alert submit queue rows whose transition no longer exists"
        );
        entry::log(Priority::Notice, &[text.as_bytes()]);
    }
    count.ok()
}
