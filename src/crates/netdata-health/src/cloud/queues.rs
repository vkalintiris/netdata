// SPDX-License-Identifier: GPL-3.0-or-later
//! The tables for Cloud. `alert_queue` has the events that wait, since another one of the same alert may follow. `aclk_queue` has
//! those that are to be sent, one for each alert, and `alert_version` what Cloud has. Both queues put a newer event into the row
//! of an older one, at any time. So who is done with an event deletes the row only if it still has that event.

use std::sync::atomic::{AtomicI64, Ordering};

use netdata_agent::log::Priority;
use netdata_agent::sql::{Prepared, Statement, Value};
use netdata_health_engine::cloud::delay;

use super::Event;
use crate::entry::{self, Pinned, clock};

/// One that failed, or left an event, looks at the queue again after so many seconds.
const RETRY: i64 = 10;

/// How many batches of events are taken as sent at once.
const MOST_BATCHES: usize = 10;

/// Only the latest event of an alert that is saved. Its events can be saved out of order, since METASYNC saves those of made and
/// removed alerts and the health thread its own: an older one that comes later must not take the place of a newer one, nor go
/// out after it.
const QUEUE: Statement = Statement::often(
    "INSERT INTO alert_queue (host_id, health_log_id, unique_id, alarm_id, status, date_scheduled) \
     SELECT @host_id, @health_log_id, @unique_id, @alarm_id, @new_status, @delay FROM health_log hl \
     WHERE hl.health_log_id = @health_log_id AND hl.last_transition_id = @transition_id \
     AND EXISTS (SELECT 1 FROM health_log_detail hld WHERE hld.transition_id = @transition_id) \
     ON CONFLICT (host_id, health_log_id, alarm_id) \
     DO UPDATE SET status = excluded.status, unique_id = excluded.unique_id, \
     date_scheduled = MIN(date_scheduled, excluded.date_scheduled)",
);

const DUE: Statement = Statement::often(
    "SELECT health_log_id, unique_id, status, rowid \
     FROM alert_queue WHERE host_id = @host_id AND date_scheduled <= UNIXEPOCH() \
     AND (alarm_id = 0 OR NOT @only_alerts_d) ORDER BY rowid ASC",
);

/// What waits in `aclk_queue` will change what Cloud knows. Without a connection an alert can be raised and be well again: Cloud
/// would then hear of the first change only.
const KNOWN: Statement = Statement::often(
    "SELECT status FROM alert_version WHERE health_log_id = @health_log_id AND NOT EXISTS \
     (SELECT 1 FROM aclk_queue q WHERE q.host_id = @host_id AND q.health_log_id = alert_version.health_log_id)",
);

const HAS_NO_CONDITION: Statement = Statement::often(
    "SELECT hld.unique_id FROM health_log hl, alert_hash ah, health_log_detail hld \
     WHERE hld.unique_id = @unique_id AND hl.config_hash_id = ah.hash_id AND hld.health_log_id = hl.health_log_id \
     AND hl.health_log_id = @health_log_id AND hl.host_id = @host_id AND ah.warn IS NULL AND ah.crit IS NULL",
);

const MOVE_KNOWN: Statement = Statement::often(
    "UPDATE alert_version SET unique_id = @unique_id WHERE health_log_id = @health_log_id",
);

/// Only an event that still waits: the health thread and the push both read `alert_queue`, and while one of them is at an event the
/// other can have submitted a newer one of the same alert.
const SUBMIT_WAITING: Statement = Statement::often(
    "INSERT INTO aclk_queue (host_id, health_log_id, unique_id, date_created) \
     SELECT host_id, health_log_id, unique_id, UNIXEPOCH() FROM alert_queue \
     WHERE host_id = @host_id AND rowid = @row AND unique_id = @unique_id \
     ON CONFLICT(host_id, health_log_id) DO UPDATE SET unique_id=excluded.unique_id, \
     date_created=excluded.date_created",
);

const SUBMIT: Statement = Statement::new(
    "INSERT INTO aclk_queue (host_id, health_log_id, unique_id, date_created) \
     VALUES (@host_id, @health_log_id, @unique_id, UNIXEPOCH()) \
     ON CONFLICT(host_id, health_log_id) DO UPDATE SET unique_id=excluded.unique_id, \
     date_created=excluded.date_created",
);

const TAKE_OFF_QUEUE: Statement = Statement::often(
    "DELETE FROM alert_queue WHERE host_id = @host_id AND rowid = @row AND unique_id = @unique_id",
);

const NEXT_DUE: Statement =
    Statement::often("SELECT MIN(date_scheduled) FROM alert_queue WHERE host_id = @host_id");

const SUBMITTED: Statement = Statement::new(concat!(
    "SELECT aq.sequence_id, hld.unique_id, hld.when_key, hld.new_status, hld.health_log_id \
     FROM health_log hl, aclk_queue aq, alert_hash ah, health_log_detail hld \
     WHERE hld.unique_id = aq.unique_id AND hld.health_log_id = aq.health_log_id \
     AND hl.config_hash_id = ah.hash_id \
     AND hl.host_id = @host_id AND aq.host_id = hl.host_id AND hl.health_log_id = hld.health_log_id \
     ORDER BY aq.sequence_id ASC LIMIT ",
    most_events!()
));

static NOTE_SENT: Statement = Statement::new(
    "INSERT INTO alert_version (health_log_id, unique_id, status, version, date_submitted) \
     VALUES (@health_log_id, @unique_id, @status, @version, UNIXEPOCH()) \
     ON CONFLICT(health_log_id) DO UPDATE SET status = excluded.status, version = excluded.version, \
     unique_id=excluded.unique_id, date_submitted=excluded.date_submitted",
);

static TAKE_OFF_SUBMITTED: Statement = Statement::new(
    "DELETE FROM aclk_queue WHERE host_id = @host_id AND sequence_id = @sequence_id AND unique_id = @unique_id \
     RETURNING sequence_id",
);

/// Two steps, the new rows first: between them others find rows too many, which were there before, but none is missing.
const REBUILD: Statement = Statement::new(
    "INSERT INTO alert_version (health_log_id, unique_id, status, version, date_submitted) \
     SELECT hl.health_log_id, hld.unique_id, hld.new_status, hld.when_key, UNIXEPOCH() \
     FROM health_log hl, health_log_detail hld WHERE \
     hl.host_id = @host_id AND hld.health_log_id = hl.health_log_id AND hld.transition_id = hl.last_transition_id \
     ON CONFLICT(health_log_id) DO UPDATE SET status = excluded.status, version = excluded.version, \
     unique_id=excluded.unique_id, date_submitted=excluded.date_submitted",
);

const REBUILD_WITHOUT_EVENT: Statement = Statement::new(
    "DELETE FROM alert_version WHERE health_log_id IN (SELECT health_log_id FROM health_log WHERE host_id = @host_id) \
     AND NOT EXISTS (SELECT 1 FROM health_log hl, health_log_detail hld WHERE \
     hl.health_log_id = alert_version.health_log_id AND hld.health_log_id = hl.health_log_id \
     AND hld.transition_id = hl.last_transition_id)",
);

const SUM: Statement = Statement::new(
    "SELECT SUM(version) FROM health_log hl, alert_version av \
     WHERE hl.host_id = @host_uuid AND hl.health_log_id = av.health_log_id AND av.status <> -2",
);

/// Events that can never be sent: `messages` needs the event, its alert and its rule, and one of them is gone. The age is for one
/// that was just queued. An event that only waits for the connection stays, however old it is. SQLite has the whole answer in
/// memory, so the number is limited; the rest is for the next time.
const REAP: Statement = Statement::new(
    "DELETE FROM aclk_queue WHERE sequence_id IN \
     (SELECT q.sequence_id FROM aclk_queue q WHERE q.date_created < UNIXEPOCH() - @age AND NOT EXISTS \
     (SELECT 1 FROM health_log hl, health_log_detail hld, alert_hash ah \
     WHERE hl.health_log_id = q.health_log_id AND hl.host_id = q.host_id \
     AND hld.health_log_id = q.health_log_id AND hld.unique_id = q.unique_id \
     AND ah.hash_id = hl.config_hash_id) \
     LIMIT @limit) \
     RETURNING sequence_id",
);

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

/// An event that is due.
struct Due {
    alert_row: i64,
    entry: u32,
    status: i32,
    row: i64,
}

/// Cloud hears of the event later, if the alert has not changed again meanwhile.
pub(crate) fn queue(node: Pinned<'_>, event: &Event) {
    if !node.is_in_cloud() {
        return;
    }
    let due = event
        .when
        .saturating_add(delay(event.old_status, event.status));
    let is_done = QUEUE.run_only(&[
        Value::uuid(node.id()),
        Value::number(event.row),
        Value::number(event.entry),
        Value::number(event.alert),
        Value::number(event.status),
        Value::number(due),
        Value::uuid(&event.transition),
    ]);
    // also if it is not the latest event: then somebody looks once for nothing
    if is_done.is_ok() {
        node.of.cloud.lower_due(due);
    }
}

/// Puts the events that are due into the queue to Cloud, if it does not know their status. Returns whether there were any.
pub(super) fn pass_on(node: Pinned<'_>, which: Which) -> bool {
    let now = clock();
    // before the queue is read: who queues an event from now on lowers it again
    if !node.of.cloud.take_due(now) {
        return false;
    }
    let mut events = Vec::new();
    let only_alerts_d = which == Which::OfAlertsD;
    let values = [Value::uuid(node.id()), Value::number(only_alerts_d)];
    let is_read = DUE.run(&values, |row| {
        events.push(Due {
            alert_row: row.number(0),
            entry: row.number(1) as u32,
            status: row.number(2) as i32,
            row: row.number(3),
        });
    });

    let is_in_cloud = node.is_in_cloud();
    let (mut queued, mut kept) = (0, 0);
    for event in &events {
        let submitted = if is_in_cloud {
            submit(node, event)
        } else {
            Ok(false)
        };
        let Ok(is_queued) = submitted else {
            kept += 1;
            continue;
        };
        queued += usize::from(is_queued);
        let _ = TAKE_OFF_QUEUE.run_only(&[
            Value::uuid(node.id()),
            Value::number(event.row),
            Value::number(event.entry),
        ]);
    }
    if !events.is_empty() {
        let text = format!(
            " (N/A)]: Processed {} entries, queued {queued}, kept {kept}",
            events.len()
        );
        super::note(&[b"ACLK STA [", &node.name(), text.as_bytes()]);
    }

    // one that is still there is due, so the next call takes it
    let next = (is_read.is_ok() && kept == 0)
        .then(|| next_due(node))
        .flatten();
    let retry = now.saturating_add(RETRY);
    node.of.cloud.lower_due(next.unwrap_or(retry));
    queued > 0
}

/// Whether the event goes to Cloud. `Err` if the database did not say or do it.
fn submit(node: Pinned<'_>, event: &Due) -> Result<bool, ()> {
    let mut is_known = false;
    let values = [Value::number(event.alert_row), Value::uuid(node.id())];
    if KNOWN
        .run(&values, |row| {
            is_known = row.number(0) as i32 == event.status;
        })
        .is_err()
    {
        return Err(());
    }
    if is_known {
        let _ = MOVE_KNOWN.run_only(&[Value::number(event.entry), Value::number(event.alert_row)]);
        return Ok(false);
    }

    let mut has_no_condition = false;
    let values = [
        Value::number(event.entry),
        Value::number(event.alert_row),
        Value::uuid(node.id()),
    ];
    let _ = HAS_NO_CONDITION.run(&values, |_| has_no_condition = true);
    if has_no_condition {
        return Ok(false);
    }
    let is_done = SUBMIT_WAITING.run_only(&[
        Value::uuid(node.id()),
        Value::number(event.row),
        Value::number(event.entry),
    ]);
    is_done.map(|()| true).map_err(|_| ())
}

pub(super) fn submit_entry(node: Pinned<'_>, alert_row: i64, entry: u32) -> bool {
    SUBMIT
        .run_only(&[
            Value::uuid(node.id()),
            Value::number(alert_row),
            Value::number(entry),
        ])
        .is_ok()
}

/// The time at which the next event is due. `None` if the database did not say.
fn next_due(node: Pinned<'_>) -> Option<i64> {
    let mut next = None;
    let _ = NEXT_DUE.run(&[Value::uuid(node.id())], |row| {
        next = Some(if row.is_null(0) {
            i64::MAX
        } else {
            row.number(0)
        });
    });
    super::pause();
    next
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
    let _ = SUBMITTED.run(&[Value::uuid(node.id())], |row| {
        let sent = Sent {
            place: row.number(0),
            entry: row.number(1),
            version: row.number(2),
            status: row.number(3) as i32,
            alert_row: row.number(4),
        };
        events.push(sent);
    });
    let mut may_have_more = events.len() == most_events!();
    let mut are_noted = true;
    let tables = Tables::new();
    for event in events {
        if tables.note(&event) {
            may_have_more |= !tables.take_off(node, &event);
        } else {
            are_noted = false;
        }
    }
    are_noted.then_some(may_have_more).ok_or(())
}

/// An event that Cloud has, or is taken to have.
pub(super) struct Sent {
    /// In the queue to Cloud.
    pub(super) place: i64,
    pub(super) entry: i64,
    pub(super) version: i64,
    pub(super) status: i32,
    pub(super) alert_row: i64,
}

/// The tables, for events that are sent one after the other.
pub(super) struct Tables {
    note: Prepared<'static>,
    take_off: Prepared<'static>,
}

impl Tables {
    pub(super) fn new() -> Self {
        Self {
            note: Prepared::new(&NOTE_SENT),
            take_off: Prepared::new(&TAKE_OFF_SUBMITTED),
        }
    }

    /// Before `take_off`: between the two, `KNOWN` must not answer with the status of before. `false` if it did not work.
    pub(super) fn note(&self, event: &Sent) -> bool {
        let values = [
            Value::number(event.alert_row),
            Value::number(event.entry),
            Value::number(event.status),
            Value::number(event.version),
        ];
        self.note.run_only(&values).is_ok()
    }

    /// `false` if the row has a newer event by now.
    pub(super) fn take_off(&self, node: Pinned<'_>, event: &Sent) -> bool {
        let mut is_gone = false;
        let values = [
            Value::uuid(node.id()),
            Value::number(event.place),
            Value::number(event.entry),
        ];
        let _ = self.take_off.run(&values, |_| is_gone = true);
        is_gone
    }
}

/// Makes what Cloud has equal to the last events of the alerts, for a snapshot.
pub(super) fn rebuild(node: Pinned<'_>) -> bool {
    let node = [Value::uuid(node.id())];
    REBUILD.run_only(&node).is_ok() && REBUILD_WITHOUT_EVENT.run_only(&node).is_ok()
}

/// The sum of the versions that Cloud has, as far as we know.
pub(super) fn sum(id: &[u8; 16]) -> u64 {
    let mut sum = 0;
    let _ = SUM.run(&[Value::uuid(id)], |row| sum = row.number(0) as u64);
    sum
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
    let mut count = 0;
    let values = [Value::number(age), Value::number(REAP_MOST)];
    let is_done = REAP.run(&values, |_| count += 1);
    if count != 0 {
        let text = format!(
            "ACLK: reaped {count} alert submit queue rows whose transition no longer exists"
        );
        entry::log(Priority::Notice, &[text.as_bytes()]);
    }
    is_done.ok().map(|()| count)
}
