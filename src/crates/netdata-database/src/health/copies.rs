// SPDX-License-Identifier: GPL-3.0-or-later
//! The copies of the alerts of `alerts.d`, from which Netdata Cloud gets them. A row of `health_log` stands for a name and a chart on a
//! node, and not for one alert: a new alert with the same ones goes on in the row.
use super::{Rule, text};
use crate::{failure::Failure, loose, meta::Meta, work::Work};
use rusqlite::params;
use std::collections::HashSet;

/// A copy with its last event. Times are in seconds.
#[derive(Clone, Debug, PartialEq)]
pub struct Copy {
    /// `health_log_id`.
    pub row: i64,
    pub node: [u8; 16],
    pub name: String,
    pub chart: String,
    /// The number of the row for older Agents and for Cloud, not that of the alert.
    pub alert: i64,
    /// The number of the last event. It grows with each event of the row.
    pub number: i64,
    pub transition: [u8; 16],
    pub status: i64,
    pub when_s: i64,
    pub rule: [u8; 16],
    /// Since when there is no data, or 0.
    pub no_data_s: i64,
    /// People want to hear of the end.
    pub notifies_clear: bool,
    /// The status that Cloud has of it.
    pub in_cloud: i64,
}

/// The texts of a copy that do not depend on its events.
#[derive(Clone, Copy, Debug)]
pub struct Description<'a> {
    pub rule: &'a [u8; 16],
    pub recipient: &'a str,
    pub units: &'a str,
    pub context: &'a str,
    pub chart_name: &'a str,
}

/// An event of a copy.
#[derive(Clone, Copy, Debug)]
pub struct NewEvent<'a> {
    pub row: i64,
    pub alert: i64,
    pub number: i64,
    pub when_s: i64,
    pub duration_s: i64,
    pub raised_for_s: i64,
    pub status: i64,
    pub old_status: i64,
    pub no_data_s: i64,
    pub value: f64,
    pub old_value: f64,
    pub transition: &'a [u8; 16],
    pub summary: &'a str,
    pub info: &'a str,
}

/// The end of a copy of which only the row is known.
#[derive(Clone, Copy, Debug)]
pub struct EndOfCopy<'a> {
    pub row: i64,
    /// The number of the last event, whose texts the new one gets.
    pub last: i64,
    pub number: i64,
    pub when_s: i64,
    pub status: i64,
    pub transition: &'a [u8; 16],
    /// Comes before the info of the last one.
    pub why: &'a str,
}

/// The texts of the last event as they are now.
#[derive(Clone, Copy, Debug)]
pub struct Again<'a> {
    pub row: i64,
    pub last: i64,
    /// It gets another number, so that one that is just being sent does not take it off the queue.
    pub number: i64,
    pub no_data_s: i64,
    pub summary: &'a str,
    pub info: &'a str,
}

/// The last event of an alert of `health.d`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Heir {
    pub row: i64,
    pub number: i64,
    pub status: i64,
    pub when_s: i64,
}

impl Meta {
    /// All copies that have an event. Those without one are deleted: the Agent ended before it was written.
    pub fn copies(&self) -> Result<Vec<Copy>, Failure> {
        self.write(|work| {
            work.run(
                "DELETE FROM health_log WHERE kind = 1 AND NOT EXISTS (SELECT 1 FROM health_log_detail d \
                 WHERE d.health_log_id = health_log.health_log_id AND d.transition_id = health_log.last_transition_id)",
                [],
            )
        })?;
        let mut copies = Vec::new();
        self.read(|work| {
            work.each(
                "SELECT l.host_id, l.name, l.chart, l.health_log_id, l.alarm_id, d.unique_id, d.transition_id, d.new_status, \
                 d.when_key, l.config_hash_id, d.updates_id, h.options IS NULL, v.status FROM health_log l \
                 JOIN health_log_detail d ON d.health_log_id = l.health_log_id AND d.transition_id = l.last_transition_id \
                 LEFT JOIN alert_hash h ON h.hash_id = l.config_hash_id \
                 LEFT JOIN alert_version v ON v.health_log_id = l.health_log_id WHERE l.kind = 1",
                [],
                |row| {
                    let uuid = |column| loose::uuid(row, column).unwrap_or_default();
                    let text = |column| loose::text(row, column).unwrap_or_default();
                    let number = |column| loose::integer(row, column);
                    copies.push(Copy {
                        node: uuid(0),
                        name: text(1),
                        chart: text(2),
                        row: number(3),
                        alert: number(4),
                        number: number(5),
                        transition: uuid(6),
                        status: number(7),
                        when_s: number(8),
                        rule: uuid(9),
                        no_data_s: number(10),
                        notifies_clear: number(11) != 0,
                        in_cloud: number(12),
                    });
                    true
                },
            )
        })?;
        Ok(copies)
    }

    /// The rows of `health_log`, of all kinds, of which an event waits for Cloud.
    pub fn rows_with_waiting_events(&self) -> Result<HashSet<i64>, Failure> {
        let mut rows = HashSet::new();
        self.read(|work| {
            work.each(
                "SELECT health_log_id FROM alert_queue UNION SELECT health_log_id FROM aclk_queue",
                [],
                |row| {
                    rows.insert(loose::integer(row, 0));
                    true
                },
            )
        })?;
        Ok(rows)
    }

    /// Stores a rule of `alerts.d`. Of one that is stored only the place where it is written changes.
    pub fn store_rule_of_copies(&self, rule: &Rule<'_>, now_s: i64) -> Result<(), Failure> {
        self.write(|work| {
            work.run(
                "INSERT INTO alert_hash (hash_id, template, on_key, class, component, type, every, p_update_every, units, \
                 calc, warn, crit, to_key, summary, info, options, source, date_updated, kind) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1) \
                 ON CONFLICT (hash_id) DO UPDATE SET source = excluded.source, date_updated = excluded.date_updated",
                params![
                    rule.id.known(),
                    text(rule.template),
                    text(rule.on),
                    text(rule.class),
                    text(rule.component),
                    text(rule.kind),
                    text(rule.every),
                    rule.update_every,
                    text(rule.units),
                    text(rule.calculation),
                    text(rule.warning),
                    text(rule.critical),
                    text(rule.recipient),
                    text(rule.summary),
                    text(rule.info),
                    text(rule.options),
                    text(rule.source),
                    now_s,
                ],
            )
        })
    }

    /// Makes a copy without an event. Its number is above all others of its node, and at least `first`. Returns its row and number.
    pub fn create_copy(
        &self,
        node: &[u8; 16],
        name: &str,
        chart: &str,
        first: i64,
    ) -> Result<(i64, i64), Failure> {
        let mut made = None;
        self.write(|work| {
            // An older Agent took these alerts for its own and gave the next numbers to alerts of `health.d`.
            work.each(
                "INSERT INTO health_log (host_id, alarm_id, name, chart, kind) \
                 SELECT ?1, max(?2, 1 + ifnull(max(alarm_id), 0)), ?3, ?4, 1 FROM health_log WHERE host_id = ?1 \
                 RETURNING health_log_id, alarm_id",
                params![node, first, name, chart],
                |row| {
                    made = Some((loose::integer(row, 0), loose::integer(row, 1)));
                    true
                },
            )
        })?;
        made.ok_or(Failure::Failed)
    }

    pub fn describe_copy(&self, row: i64, copy: &Description<'_>) -> Result<(), Failure> {
        self.write(|work| describe(work, row, copy))
    }

    /// Stores an event of a copy as its last one.
    pub fn store_event_of_copy(&self, event: &NewEvent<'_>) -> Result<(), Failure> {
        self.write(|work| {
            // what an Agent wrote that ended before it was the last one
            work.run(
                "DELETE FROM health_log_detail WHERE health_log_id = ? AND unique_id >= ?",
                [event.row, event.number],
            )?;
            work.run(
                "INSERT INTO health_log_detail (health_log_id, unique_id, alarm_id, alarm_event_id, when_key, duration, \
                 non_clear_duration, delay_up_to_timestamp, new_status, old_status, updates_id, new_value, old_value, \
                 transition_id, summary, info, \
                 updated_by_id, flags, exec_run_timestamp, exec_code, delay, last_repeat, global_id) \
                 VALUES (?1, ?2, ?3, ?2, ?4, ?5, ?6, ?4, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, 0, 0, 0, 0, 0, 0, 0)",
                params![
                    event.row,
                    event.number,
                    event.alert,
                    event.when_s,
                    event.duration_s,
                    event.raised_for_s,
                    event.status,
                    event.old_status,
                    event.no_data_s,
                    event.value,
                    event.old_value,
                    event.transition,
                    event.summary,
                    event.info,
                ],
            )?;
            set_last(work, event.row, event.transition)
        })
    }

    /// Stores the end of a copy as its last event.
    pub fn end_copy(&self, end: &EndOfCopy<'_>) -> Result<(), Failure> {
        self.write(|work| {
            work.run(
                "INSERT INTO health_log_detail (health_log_id, unique_id, alarm_id, alarm_event_id, when_key, duration, \
                 non_clear_duration, delay_up_to_timestamp, new_status, old_status, updates_id, new_value, old_value, \
                 transition_id, summary, info, \
                 updated_by_id, flags, exec_run_timestamp, exec_code, delay, last_repeat, global_id) \
                 SELECT health_log_id, ?1, alarm_id, ?1, ?2, ?2 - when_key, 0, ?2, ?3, new_status, 0, new_value, new_value, \
                 ?4, summary, ?5 || info, 0, 0, 0, 0, 0, 0, 0 FROM health_log_detail \
                 WHERE health_log_id = ?6 AND unique_id = ?7",
                params![end.number, end.when_s, end.status, end.transition, end.why, end.row, end.last],
            )?;
            set_last(work, end.row, end.transition)
        })
    }

    /// Deletes the events of a copy before this one. One that Cloud did not get yet stays until then, or people would not hear of an
    /// alert that was short.
    pub fn forget_events_of_copy(&self, row: i64, before: i64) -> Result<(), Failure> {
        self.write(|work| {
            work.run(
                "DELETE FROM health_log_detail WHERE health_log_id = ?1 AND unique_id < ?2 \
                 AND unique_id NOT IN (SELECT unique_id FROM aclk_queue WHERE health_log_id = ?1)",
                [row, before],
            )
        })
    }

    /// Gives the last event of a copy the texts of now.
    pub fn repeat_event_of_copy(
        &self,
        event: &Again<'_>,
        copy: &Description<'_>,
    ) -> Result<(), Failure> {
        self.write(|work| {
            describe(work, event.row, copy)?;
            work.run(
                "UPDATE health_log_detail SET unique_id = ?, updates_id = ?, summary = ?, info = ? \
                 WHERE health_log_id = ? AND unique_id = ?",
                params![
                    event.number,
                    event.no_data_s,
                    event.summary,
                    event.info,
                    event.row,
                    event.last
                ],
            )?;
            work.run(
                "UPDATE alert_queue SET unique_id = ? WHERE health_log_id = ?",
                [event.number, event.row],
            )
        })
    }

    /// Deletes a copy with all of its events, also those that wait for Cloud.
    pub fn delete_copy(&self, row: i64) -> Result<(), Failure> {
        self.write(|work| {
            [
                "DELETE FROM health_log WHERE health_log_id = ?",
                "DELETE FROM health_log_detail WHERE health_log_id = ?",
                "DELETE FROM alert_version WHERE health_log_id = ?",
                "DELETE FROM alert_queue WHERE health_log_id = ?",
                "DELETE FROM aclk_queue WHERE health_log_id = ?",
            ]
            .into_iter()
            .try_for_each(|sql| work.run(sql, [row]))
        })
    }

    /// The last events of the alerts of `health.d` with this name and chart, the oldest first.
    pub fn heirs(&self, node: &[u8; 16], name: &str, chart: &str) -> Result<Vec<Heir>, Failure> {
        let mut heirs = Vec::new();
        self.read(|work| {
            work.each(
                "SELECT l.health_log_id, d.unique_id, d.new_status, d.when_key FROM health_log l \
                 JOIN health_log_detail d ON d.health_log_id = l.health_log_id AND d.transition_id = l.last_transition_id \
                 WHERE l.host_id = ? AND l.name = ? AND l.chart = ? AND l.kind IS NOT 1 ORDER BY d.unique_id",
                params![node, name, chart],
                |row| {
                    heirs.push(Heir {
                        row: loose::integer(row, 0),
                        number: loose::integer(row, 1),
                        status: loose::integer(row, 2),
                        when_s: loose::integer(row, 3),
                    });
                    true
                },
            )
        })?;
        Ok(heirs)
    }
}

fn describe(work: &Work<'_>, row: i64, copy: &Description<'_>) -> Result<(), Failure> {
    work.run(
        "UPDATE health_log SET config_hash_id = ?, recipient = ?, units = ?, chart_context = ?, chart_name = ? \
         WHERE health_log_id = ?",
        params![
            copy.rule,
            copy.recipient,
            copy.units,
            copy.context,
            copy.chart_name,
            row
        ],
    )
}

fn set_last(work: &Work<'_>, row: i64, transition: &[u8; 16]) -> Result<(), Failure> {
    work.run(
        "UPDATE health_log SET last_transition_id = ? WHERE health_log_id = ?",
        params![transition, row],
    )
}
