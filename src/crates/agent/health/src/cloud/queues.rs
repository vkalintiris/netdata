// SPDX-License-Identifier: GPL-3.0-or-later
//! The tables for Cloud. `alert_queue` has the events that wait, since another one of the same alert may follow. `aclk_queue` has
//! those that are to be sent, one for each alert, and `alert_version` what Cloud has. Both queues put a newer event into the row
//! of an older one, at any time. So who is done with an event deletes the row only if it still has that event.

use netdata_health_engine::cloud::delay;

use super::Event;
use crate::busy::Db;
use crate::host::Pinned;
use crate::sql::{Id, Refused, Value, each, number, run};

/// One that failed, or left an event, looks at the queue again after so many seconds.
const RETRY: i64 = 10;

/// How many batches of events are taken as sent at once.
const MOST_BATCHES: usize = 10;

/// Only the latest event of an alert that is saved. Its events can be saved out of order, when the database refused
/// one: an older one that comes later must not take the place of a newer one, nor go
/// out after it.
const QUEUE: &str = "INSERT INTO alert_queue (host_id, health_log_id, unique_id, alarm_id, status, date_scheduled) \
     SELECT @host_id, @health_log_id, @unique_id, @alarm_id, @new_status, @delay FROM health_log hl \
     WHERE hl.health_log_id = @health_log_id AND hl.last_transition_id = @transition_id \
     AND EXISTS (SELECT 1 FROM health_log_detail hld WHERE hld.transition_id = @transition_id) \
     ON CONFLICT (host_id, health_log_id, alarm_id) \
     DO UPDATE SET status = excluded.status, unique_id = excluded.unique_id, \
     date_scheduled = MIN(date_scheduled, excluded.date_scheduled)";

const DUE: &str = "SELECT health_log_id, unique_id, status, rowid \
     FROM alert_queue WHERE host_id = @host_id AND date_scheduled <= @now \
     AND (alarm_id = 0 OR NOT @only_alerts_d) ORDER BY rowid ASC";

/// What waits in `aclk_queue` will change what Cloud knows. Without a connection an alert can be raised and be well again: Cloud
/// would then hear of the first change only.
const KNOWN: &str = "SELECT status FROM alert_version WHERE health_log_id = @health_log_id AND NOT EXISTS \
     (SELECT 1 FROM aclk_queue q WHERE q.host_id = @host_id AND q.health_log_id = alert_version.health_log_id)";

const HAS_NO_CONDITION: &str = "SELECT hld.unique_id FROM health_log hl, alert_hash ah, health_log_detail hld \
     WHERE hld.unique_id = @unique_id AND hl.config_hash_id = ah.hash_id AND hld.health_log_id = hl.health_log_id \
     AND hl.health_log_id = @health_log_id AND hl.host_id = @host_id AND ah.warn IS NULL AND ah.crit IS NULL";

const MOVE_KNOWN: &str =
    "UPDATE alert_version SET unique_id = @unique_id WHERE health_log_id = @health_log_id";

/// Only an event that still waits: the health thread and the push both read `alert_queue`, and while one of them is at an event the
/// other can have submitted a newer one of the same alert.
const SUBMIT_WAITING: &str = "INSERT INTO aclk_queue (host_id, health_log_id, unique_id, date_created) \
     SELECT host_id, health_log_id, unique_id, @now FROM alert_queue \
     WHERE host_id = @host_id AND rowid = @row AND unique_id = @unique_id \
     ON CONFLICT(host_id, health_log_id) DO UPDATE SET unique_id=excluded.unique_id, \
     date_created=excluded.date_created";

const SUBMIT: &str = "INSERT INTO aclk_queue (host_id, health_log_id, unique_id, date_created) \
     VALUES (@host_id, @health_log_id, @unique_id, @now) \
     ON CONFLICT(host_id, health_log_id) DO UPDATE SET unique_id=excluded.unique_id, \
     date_created=excluded.date_created";

const TAKE_OFF_QUEUE: &str =
    "DELETE FROM alert_queue WHERE host_id = @host_id AND rowid = @row AND unique_id = @unique_id";

const NEXT_DUE: &str = "SELECT MIN(date_scheduled) FROM alert_queue WHERE host_id = @host_id";

const SUBMITTED: &str = concat!(
    "SELECT aq.sequence_id, hld.unique_id, hld.when_key, hld.new_status, hld.health_log_id \
     FROM health_log hl, aclk_queue aq, alert_hash ah, health_log_detail hld \
     WHERE hld.unique_id = aq.unique_id AND hld.health_log_id = aq.health_log_id \
     AND hl.config_hash_id = ah.hash_id \
     AND hl.host_id = @host_id AND aq.host_id = hl.host_id AND hl.health_log_id = hld.health_log_id \
     ORDER BY aq.sequence_id ASC LIMIT ",
    most_events!()
);

const NOTE_SENT: &str = "INSERT INTO alert_version (health_log_id, unique_id, status, version, date_submitted) \
     VALUES (@health_log_id, @unique_id, @status, @version, @now) \
     ON CONFLICT(health_log_id) DO UPDATE SET status = excluded.status, version = excluded.version, \
     unique_id=excluded.unique_id, date_submitted=excluded.date_submitted";

const TAKE_OFF_SUBMITTED: &str = "DELETE FROM aclk_queue WHERE host_id = @host_id AND sequence_id = @sequence_id AND unique_id = @unique_id \
     RETURNING sequence_id";

/// Two steps, the new rows first: between them others find rows too many, which were there before, but none is missing.
const REBUILD: &str = "INSERT INTO alert_version (health_log_id, unique_id, status, version, date_submitted) \
     SELECT hl.health_log_id, hld.unique_id, hld.new_status, hld.when_key, @now \
     FROM health_log hl, health_log_detail hld WHERE \
     hl.host_id = @host_id AND hld.health_log_id = hl.health_log_id AND hld.transition_id = hl.last_transition_id \
     ON CONFLICT(health_log_id) DO UPDATE SET status = excluded.status, version = excluded.version, \
     unique_id=excluded.unique_id, date_submitted=excluded.date_submitted";

const REBUILD_WITHOUT_EVENT: &str = "DELETE FROM alert_version WHERE health_log_id IN (SELECT health_log_id FROM health_log WHERE host_id = @host_id) \
     AND NOT EXISTS (SELECT 1 FROM health_log hl, health_log_detail hld WHERE \
     hl.health_log_id = alert_version.health_log_id AND hld.health_log_id = hl.health_log_id \
     AND hld.transition_id = hl.last_transition_id)";

const SUM: &str = "SELECT SUM(version) FROM health_log hl, alert_version av \
     WHERE hl.host_id = @host_uuid AND hl.health_log_id = av.health_log_id AND av.status <> -2";

/// Events that can never be sent: `messages` needs the event, its alert and its rule, and one of them is gone. The age is for one
/// that was just queued. An event that only waits for the connection stays, however old it is. SQLite has the whole answer in
/// memory, so the number is limited; the rest is for the next time.
const REAP: &str = "DELETE FROM aclk_queue WHERE sequence_id IN \
     (SELECT q.sequence_id FROM aclk_queue q WHERE q.date_created < @oldest AND NOT EXISTS \
     (SELECT 1 FROM health_log hl, health_log_detail hld, alert_hash ah \
     WHERE hl.health_log_id = q.health_log_id AND hl.host_id = q.host_id \
     AND hld.health_log_id = q.health_log_id AND hld.unique_id = q.unique_id \
     AND ah.hash_id = hl.config_hash_id) \
     LIMIT @limit) \
     RETURNING sequence_id";

const REAP_AGE: i64 = 3600;
const REAP_MOST: u32 = 1000;
pub(super) const REAP_EVERY: i64 = 3600;
pub(super) const REAP_RETRY: i64 = 60;

/// Whose events a node passes on.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Which {
    All,
    OfAlertsD,
}

/// An event that is due.
struct Due {
    alert_row: i64,
    entry: i64,
    status: i64,
    row: i64,
}

/// An event that Cloud has, or is taken to have.
pub(super) struct Sent {
    /// In the queue to Cloud.
    pub(super) place: i64,
    pub(super) entry: i64,
    pub(super) version: i64,
    pub(super) status: i64,
    pub(super) alert_row: i64,
}

/// Cloud hears of the event later, if the alert has not changed again meanwhile.
///
/// The error has to reach the transaction of the caller: where SQLite rolls back by itself, as on a full disk, what follows would
/// be committed statement by statement, and saved a second time.
pub(crate) fn queue(conn: Db<'_>, node: Pinned<'_>, event: &Event) -> Result<(), Refused> {
    if !node.is_in_cloud() {
        return Ok(());
    }
    let due = event
        .when
        .saturating_add(delay(event.old_status, event.status));
    let values = [
        Value::Id(node.id()),
        Value::number(event.row),
        Value::number(event.entry),
        Value::number(event.alert),
        Value::number(event.status),
        Value::number(due),
        Value::Id(&event.transition),
    ];
    // also if it is not the latest event: then somebody looks once for nothing
    run(conn, QUEUE, &values)?;
    node.of.cloud.lower_due(due);
    Ok(())
}

impl Pinned<'_> {
    /// Puts the events that are due into the queue to Cloud, if it does not know their status. Returns whether there were any.
    pub(super) fn pass_on(self, which: Which) -> bool {
        let now = self.health.clock();
        let cloud = &self.of.cloud;
        // before the queue is read: who queues an event from now on lowers it again
        if !cloud.take_due(now) {
            return false;
        }
        let passed = self
            .health
            .with_database(|conn| Ok(self.pass_on_with(conn, which, now)));
        let (has_queued, next) = passed.unwrap_or((false, None));
        cloud.lower_due(next.unwrap_or(now.saturating_add(RETRY)));
        has_queued
    }

    /// The second answer is when the next event is due, `None` if the database did not say or not all were passed on.
    fn pass_on_with(self, conn: Db<'_>, which: Which, now: i64) -> (bool, Option<i64>) {
        let mut events = Vec::new();
        let values = [
            Value::Id(self.id()),
            Value::number(now),
            Value::number(which == Which::OfAlertsD),
        ];
        let is_read = each(conn, DUE, &values, |row| {
            events.push(Due {
                alert_row: row.number(0),
                entry: row.number(1),
                status: row.number(2),
                row: row.number(3),
            });
        });

        let is_in_cloud = self.is_in_cloud();
        let (mut queued, mut kept) = (0, 0);
        for event in &events {
            let submitted = if is_in_cloud {
                self.submit(conn, event, now)
            } else {
                Ok(false)
            };
            let Ok(is_queued) = submitted else {
                kept += 1;
                continue;
            };
            queued += usize::from(is_queued);
            let values = [
                Value::Id(self.id()),
                Value::number(event.row),
                Value::number(event.entry),
            ];
            // one that is still there is due, so the next call takes it
            let _ = run(conn, TAKE_OFF_QUEUE, &values);
        }
        if !events.is_empty() {
            super::note(&format!(
                "ACLK STA [{} (N/A)]: Processed {} entries, queued {queued}, kept {kept}",
                self.name(),
                events.len()
            ));
        }
        if is_read.is_err() || kept != 0 {
            return (queued > 0, None);
        }
        let next = number(conn, NEXT_DUE, &[Value::Id(self.id())]);
        (queued > 0, next.ok().map(|next| next.unwrap_or(i64::MAX)))
    }

    /// Whether the event goes to Cloud.
    fn submit(self, conn: Db<'_>, event: &Due, now: i64) -> Result<bool, Refused> {
        let values = [Value::number(event.alert_row), Value::Id(self.id())];
        if number(conn, KNOWN, &values)? == Some(event.status) {
            let values = [Value::number(event.entry), Value::number(event.alert_row)];
            // the number of the event only serves the snapshot, which writes it again
            let _ = run(conn, MOVE_KNOWN, &values);
            return Ok(false);
        }
        let values = [
            Value::number(event.entry),
            Value::number(event.alert_row),
            Value::Id(self.id()),
        ];
        if matches!(number(conn, HAS_NO_CONDITION, &values), Ok(Some(_))) {
            return Ok(false);
        }
        let values = [
            Value::number(now),
            Value::Id(self.id()),
            Value::number(event.row),
            Value::number(event.entry),
        ];
        run(conn, SUBMIT_WAITING, &values)?;
        Ok(true)
    }

    pub(super) fn submit_entry(self, alert_row: i64, entry: i64) -> bool {
        let values = [
            Value::Id(self.id()),
            Value::number(alert_row),
            Value::number(entry),
            Value::number(self.health.clock()),
        ];
        let done = self.health.with_database(|conn| run(conn, SUBMIT, &values));
        done.is_ok()
    }

    /// Takes the events in the queue to Cloud as sent: nobody there wants them, or a snapshot follows, which has the last one of
    /// each alert. Returns whether there may be more.
    pub(super) fn take_as_sent(self) -> bool {
        for _ in 0..MOST_BATCHES {
            let now = self.health.clock();
            let id = self.id();
            match self
                .health
                .with_database(|conn| take_batch_as_sent(conn, id, now))
            {
                Ok(true) => {}
                Ok(false) => return false,
                // not again at once
                Err(Refused) => return true,
            }
        }
        true
    }

    /// Makes what Cloud has equal to the last events of the alerts, for a snapshot.
    pub(super) fn rebuild(self) -> bool {
        let node = Value::Id(self.id());
        let now = Value::number(self.health.clock());
        let done = self.health.with_database(|conn| {
            run(conn, REBUILD, &[now, node])?;
            run(conn, REBUILD_WITHOUT_EVENT, &[node])
        });
        done.is_ok()
    }
}

/// Returns whether there may be more. `Refused` if an event is still there because it could not be noted: Cloud would never hear of
/// it, and the sums would not differ.
fn take_batch_as_sent(conn: Db<'_>, node: &Id, now: i64) -> Result<bool, Refused> {
    let mut events = Vec::new();
    each(conn, SUBMITTED, &[Value::Id(node)], |row| {
        events.push(Sent {
            place: row.number(0),
            entry: row.number(1),
            version: row.number(2),
            status: row.number(3),
            alert_row: row.number(4),
        });
    })?;
    let mut may_have_more = events.len() == most_events!();
    let mut result = Ok(());
    for event in events {
        match note(conn, &event, now) {
            Ok(()) => may_have_more |= !take_off(conn, node, &event).unwrap_or(false),
            Err(refused) => result = Err(refused),
        }
    }
    result.map(|()| may_have_more)
}

/// Before `take_off`: between the two, `KNOWN` must not answer with the status of before.
pub(super) fn note(conn: Db<'_>, event: &Sent, now: i64) -> Result<(), Refused> {
    let values = [
        Value::number(event.alert_row),
        Value::number(event.entry),
        Value::number(event.status),
        Value::number(event.version),
        Value::number(now),
    ];
    run(conn, NOTE_SENT, &values).map(|_| ())
}

/// `false` if the row has a newer event by now.
pub(super) fn take_off(conn: Db<'_>, node: &Id, event: &Sent) -> Result<bool, Refused> {
    let values = [
        Value::Id(node),
        Value::number(event.place),
        Value::number(event.entry),
    ];
    Ok(number(conn, TAKE_OFF_SUBMITTED, &values)?.is_some())
}

/// The sum of the versions that Cloud has, as far as we know.
pub(super) fn sum(conn: Db<'_>, node: &Id) -> Result<u64, Refused> {
    Ok(number(conn, SUM, &[Value::Id(node)])?.unwrap_or(0) as u64)
}

/// Deletes events that can never be sent. Returns how many.
pub(super) fn reap(conn: Db<'_>, now: i64) -> Result<usize, Refused> {
    let mut count = 0;
    let values = [Value::number(now - REAP_AGE), Value::number(REAP_MOST)];
    each(conn, REAP, &values, |_| count += 1)?;
    if count != 0 {
        tracing::info!(
            priority = "notice",
            "ACLK: reaped {count} alert submit queue rows whose transition no longer exists"
        );
    }
    Ok(count)
}
