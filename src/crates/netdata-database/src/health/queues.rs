// SPDX-License-Identifier: GPL-3.0-or-later
//! What Netdata Cloud gets of the alerts. `alert_queue` has the events that wait, since another one of the same alert may follow.
//! `aclk_queue` has those that are to be sent, one for each alert, and `alert_version` what Cloud has. Both queues put a newer event
//! into the row of an older one, at any time. So who is done with an event deletes the row only if it still has that event.
use super::{AFTER_EVENT, Event, columns_of_event, number_if_any, one};
use crate::{failure::Failure, loose, meta::Meta, work::Work};
use rusqlite::params;

/// An event that waits.
#[derive(Clone, Copy, Debug)]
pub struct Waiting {
    /// The row of the alert in `health_log`.
    pub row: i64,
    pub number: i64,
    /// 0 for one of `alerts.d`: another alert can go on in its row, and that has one place in the queue.
    pub alert: i64,
    pub status: i64,
    pub transition: [u8; 16],
    /// When it is due.
    pub due_s: i64,
}

/// An event that is due.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Due {
    /// The row of the alert in `health_log`.
    pub row: i64,
    pub number: i64,
    pub status: i64,
    /// Its place in the queue.
    place: i64,
}

/// An event that Cloud has, or is taken to have.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Sent {
    /// In the queue to Cloud.
    pub place: i64,
    pub number: i64,
    pub version: i64,
    pub status: i64,
    /// The row of the alert in `health_log`.
    pub row: i64,
}

/// What became of an event that was noted as sent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Noted {
    /// The queue has nothing more of the alert.
    Gone,
    /// The queue has a newer event of the alert.
    Replaced,
}

/// Only the latest event of an alert that is stored. Its events can be stored out of order, since METASYNC stores those of made and
/// removed alerts and the health thread its own: an older one that comes later must not take the place of a newer one, nor go out
/// after it.
pub(super) fn queue(work: &Work<'_>, node: &[u8; 16], event: &Waiting) -> Result<(), Failure> {
    work.run(
        "INSERT INTO alert_queue (host_id, health_log_id, unique_id, alarm_id, status, date_scheduled) \
         SELECT ?1, ?2, ?3, ?4, ?5, ?6 FROM health_log hl WHERE hl.health_log_id = ?2 AND hl.last_transition_id = ?7 \
         AND EXISTS (SELECT 1 FROM health_log_detail hld WHERE hld.transition_id = ?7) \
         ON CONFLICT (host_id, health_log_id, alarm_id) DO UPDATE SET status = excluded.status, \
         unique_id = excluded.unique_id, date_scheduled = MIN(date_scheduled, excluded.date_scheduled)",
        params![
            node,
            event.row,
            event.number,
            event.alert,
            event.status,
            event.due_s,
            event.transition,
        ],
    )
}

/// Whether Cloud hears of the event.
fn submit(work: &Work<'_>, node: &[u8; 16], event: &Due, now_s: i64) -> Result<bool, Failure> {
    // What waits in `aclk_queue` will change what Cloud knows. Without a connection an alert can be raised and be well again: Cloud
    // would then hear of the first change only.
    let status = one(
        work,
        "SELECT status FROM alert_version WHERE health_log_id = ?1 AND NOT EXISTS \
         (SELECT 1 FROM aclk_queue q WHERE q.host_id = ?2 AND q.health_log_id = alert_version.health_log_id)",
        params![event.row, node],
        |row| loose::integer(row, 0),
    )?;
    if status == Some(event.status) {
        work.run(
            "UPDATE alert_version SET unique_id = ? WHERE health_log_id = ?",
            [event.number, event.row],
        )?;
        return Ok(false);
    }
    let has_no_condition = one(
        work,
        "SELECT hld.unique_id FROM health_log hl, alert_hash ah, health_log_detail hld \
         WHERE hld.unique_id = ? AND hl.config_hash_id = ah.hash_id AND hld.health_log_id = hl.health_log_id \
         AND hl.health_log_id = ? AND hl.host_id = ? AND ah.warn IS NULL AND ah.crit IS NULL",
        params![event.number, event.row, node],
        |_| (),
    )?;
    if has_no_condition.is_some() {
        return Ok(false);
    }
    // Only an event that still waits: the health thread and the push both read `alert_queue`, and while one of them is at an event
    // the other can have submitted a newer one of the same alert.
    work.run(
        "INSERT INTO aclk_queue (host_id, health_log_id, unique_id, date_created) \
         SELECT host_id, health_log_id, unique_id, ? FROM alert_queue \
         WHERE host_id = ? AND rowid = ? AND unique_id = ? \
         ON CONFLICT(host_id, health_log_id) DO UPDATE SET unique_id = excluded.unique_id, \
         date_created = excluded.date_created",
        params![now_s, node, event.place, event.number],
    )?;
    Ok(true)
}

impl Meta {
    /// Has an event wait.
    pub fn queue_event(&self, node: &[u8; 16], event: &Waiting) -> Result<(), Failure> {
        self.write(|work| queue(work, node, event))
    }

    /// The events of a node that wait and are due, the oldest first. `only_copies`: only those of `alerts.d`.
    pub fn due_events(
        &self,
        node: &[u8; 16],
        only_copies: bool,
        now_s: i64,
    ) -> Result<Vec<Due>, Failure> {
        let mut events = Vec::new();
        self.read(|work| {
            work.each(
                "SELECT health_log_id, unique_id, status, rowid FROM alert_queue \
                 WHERE host_id = ? AND date_scheduled <= ? AND (alarm_id = 0 OR NOT ?) ORDER BY rowid ASC",
                params![node, now_s, only_copies],
                |row| {
                    events.push(Due {
                        row: loose::integer(row, 0),
                        number: loose::integer(row, 1),
                        status: loose::integer(row, 2),
                        place: loose::integer(row, 3),
                    });
                    true
                },
            )
        })?;
        Ok(events)
    }

    /// When the next event of a node is due. `None`: no event waits.
    pub fn next_due_s(&self, node: &[u8; 16]) -> Result<Option<i64>, Failure> {
        let sql = "SELECT MIN(date_scheduled) FROM alert_queue WHERE host_id = ?";
        let next = self.read(|work| one(work, sql, [node], |row| number_if_any(row, 0)));
        next.map(Option::flatten)
    }

    /// Takes an event that is due out of its queue. Unless Cloud knows its status already, or its rule has no condition, it goes to
    /// Cloud, and this returns `true`. `is_in_cloud`: whether Cloud knows the node.
    pub fn pass_on(
        &self,
        node: &[u8; 16],
        event: &Due,
        is_in_cloud: bool,
        now_s: i64,
    ) -> Result<bool, Failure> {
        self.write(|work| {
            let is_submitted = is_in_cloud && submit(work, node, event, now_s)?;
            work.run(
                "DELETE FROM alert_queue WHERE host_id = ? AND rowid = ? AND unique_id = ?",
                params![node, event.place, event.number],
            )?;
            Ok(is_submitted)
        })
    }

    /// Puts an event into the queue to Cloud. `alert`: the row of its alert in `health_log`.
    pub fn submit_event(
        &self,
        node: &[u8; 16],
        alert: i64,
        number: i64,
        now_s: i64,
    ) -> Result<(), Failure> {
        self.write(|work| {
            work.run(
                "INSERT INTO aclk_queue (host_id, health_log_id, unique_id, date_created) VALUES (?, ?, ?, ?) \
                 ON CONFLICT(host_id, health_log_id) DO UPDATE SET unique_id = excluded.unique_id, \
                 date_created = excluded.date_created",
                params![node, alert, number, now_s],
            )
        })
    }

    /// Gives the first events of a node that are to be sent to `visit`, the oldest first.
    pub fn submitted_events(
        &self,
        node: &[u8; 16],
        most: u32,
        mut visit: impl FnMut(&Sent, &Event<'_>),
    ) -> Result<(), Failure> {
        self.read(|work| {
            work.each(
                concat!(
                    "SELECT ",
                    columns_of_event!(),
                    ", aq.sequence_id, hld.health_log_id \
                     FROM health_log hl, aclk_queue aq, alert_hash ah, health_log_detail hld \
                     WHERE hld.unique_id = aq.unique_id AND hld.health_log_id = aq.health_log_id \
                     AND hl.config_hash_id = ah.hash_id \
                     AND hl.host_id = ? AND aq.host_id = hl.host_id AND hl.health_log_id = hld.health_log_id \
                     ORDER BY aq.sequence_id ASC LIMIT ?"
                ),
                params![node, most],
                |row| {
                    let event = Event::read(row);
                    let sent = Sent {
                        place: loose::integer(row, AFTER_EVENT),
                        number: event.number,
                        version: event.when_s,
                        status: event.status,
                        row: loose::integer(row, AFTER_EVENT + 1),
                    };
                    visit(&sent, &event);
                    true
                },
            )
        })
    }

    /// Notes that Cloud has an event, and takes it off the queue.
    pub fn note_sent(&self, node: &[u8; 16], event: &Sent, now_s: i64) -> Result<Noted, Failure> {
        self.write(|work| {
            work.run(
                "INSERT INTO alert_version (health_log_id, unique_id, status, version, date_submitted) \
                 VALUES (?, ?, ?, ?, ?) ON CONFLICT(health_log_id) DO UPDATE SET status = excluded.status, \
                 version = excluded.version, unique_id = excluded.unique_id, date_submitted = excluded.date_submitted",
                [event.row, event.number, event.status, event.version, now_s],
            )?;
            let mut noted = Noted::Replaced;
            work.each(
                "DELETE FROM aclk_queue WHERE host_id = ? AND sequence_id = ? AND unique_id = ? RETURNING sequence_id",
                params![node, event.place, event.number],
                |_| {
                    noted = Noted::Gone;
                    true
                },
            )?;
            Ok(noted)
        })
    }

    /// Gives all alerts of a node that Cloud is to have to `visit`, until it says `false`, with the version of the alert and the
    /// number of all of them.
    pub fn alerts_for_cloud(
        &self,
        node: &[u8; 16],
        mut visit: impl FnMut(&Event<'_>, i64, i64) -> bool,
    ) -> Result<(), Failure> {
        self.read(|work| {
            // one statement for the alerts and their number: other threads write to the tables between two
            work.each(
                concat!(
                    "WITH snapshot AS MATERIALIZED (SELECT ",
                    columns_of_event!(),
                    ", av.version FROM health_log hl, alert_hash ah, health_log_detail hld, alert_version av \
                     WHERE hl.config_hash_id = ah.hash_id \
                     AND hl.host_id = ? AND hl.health_log_id = hld.health_log_id \
                     AND hld.health_log_id = av.health_log_id AND av.unique_id = hld.unique_id AND av.status <> -2) \
                     SELECT snapshot.*, COUNT(*) OVER () FROM snapshot"
                ),
                [node],
                |row| {
                    let (version, count) = (AFTER_EVENT, AFTER_EVENT + 1);
                    let event = Event::read(row);
                    visit(
                        &event,
                        loose::integer(row, version),
                        loose::integer(row, count),
                    )
                },
            )
        })
    }

    /// Makes what Cloud has of a node equal to the last events of its alerts, for a snapshot.
    pub fn rebuild_versions(&self, node: &[u8; 16], now_s: i64) -> Result<(), Failure> {
        self.write(|work| {
            work.run(
                "INSERT INTO alert_version (health_log_id, unique_id, status, version, date_submitted) \
                 SELECT hl.health_log_id, hld.unique_id, hld.new_status, hld.when_key, ?2 \
                 FROM health_log hl, health_log_detail hld WHERE hl.host_id = ?1 \
                 AND hld.health_log_id = hl.health_log_id AND hld.transition_id = hl.last_transition_id \
                 ON CONFLICT(health_log_id) DO UPDATE SET status = excluded.status, version = excluded.version, \
                 unique_id = excluded.unique_id, date_submitted = excluded.date_submitted",
                params![node, now_s],
            )?;
            work.run(
                "DELETE FROM alert_version WHERE health_log_id IN (SELECT health_log_id FROM health_log WHERE host_id = ?) \
                 AND NOT EXISTS (SELECT 1 FROM health_log hl, health_log_detail hld WHERE \
                 hl.health_log_id = alert_version.health_log_id AND hld.health_log_id = hl.health_log_id \
                 AND hld.transition_id = hl.last_transition_id)",
                [node],
            )
        })
    }

    /// The sum of the versions that Cloud has of the alerts of a node.
    pub fn sum_of_versions(&self, node: &[u8; 16]) -> Result<i64, Failure> {
        let sum = self.read(|work| {
            one(
                work,
                "SELECT SUM(version) FROM health_log hl, alert_version av \
                 WHERE hl.host_id = ? AND hl.health_log_id = av.health_log_id AND av.status <> -2",
                [node],
                |row| loose::integer(row, 0),
            )
        });
        sum.map(Option::unwrap_or_default)
    }

    /// Deletes events that were queued before `before_s` and can never be sent, at most `most` of them: the event, its alert or its
    /// rule is gone. One that only waits for the connection stays, however old it is. Returns how many it deleted.
    pub fn delete_unsendable(&self, before_s: i64, most: u32) -> Result<usize, Failure> {
        let mut count = 0;
        self.write(|work| {
            // SQLite has the whole answer in memory
            work.each(
                "DELETE FROM aclk_queue WHERE sequence_id IN \
                 (SELECT q.sequence_id FROM aclk_queue q WHERE q.date_created < ? AND NOT EXISTS \
                 (SELECT 1 FROM health_log hl, health_log_detail hld, alert_hash ah \
                 WHERE hl.health_log_id = q.health_log_id AND hl.host_id = q.host_id \
                 AND hld.health_log_id = q.health_log_id AND hld.unique_id = q.unique_id \
                 AND ah.hash_id = hl.config_hash_id) LIMIT ?) RETURNING sequence_id",
                params![before_s, most],
                |_| {
                    count += 1;
                    true
                },
            )
        })?;
        Ok(count)
    }

    /// Whether Cloud has the rule with this id.
    pub fn cloud_has_rule(&self, id: &[u8; 16]) -> Result<bool, Failure> {
        let sql = "SELECT 1 FROM alert_hash_cloud WHERE hash_id = ?";
        let found = self.read(|work| one(work, sql, [id], |_| ()));
        found.map(|found| found.is_some())
    }

    /// Notes that Cloud has the rule with this id.
    pub fn note_rule_in_cloud(&self, id: &[u8; 16]) -> Result<(), Failure> {
        let sql = "INSERT OR IGNORE INTO alert_hash_cloud (hash_id) VALUES (?)";
        self.write(|work| work.run(sql, [id]))
    }
}
