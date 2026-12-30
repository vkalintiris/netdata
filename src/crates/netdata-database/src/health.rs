// SPDX-License-Identifier: GPL-3.0-or-later
//! `netdata-meta.db`: the alerts of all nodes. `health_log` has a row for each alert, `health_log_detail` one for each event of an
//! alert, and `alert_hash` the rules.
//!
//! The tables have the alerts of `health.d`, and copies of those of `alerts.d` for Netdata Cloud, see [`copies`]. The functions here
//! leave the copies alone, but a build that knows no `alerts.d` takes them for its own, and ends them.
use crate::{failure::Failure, loose, meta::Meta, work::Work};
use rusqlite::{Row, params, types::ValueRef};

pub mod copies;
pub mod history;
pub mod queues;

#[cfg(feature = "promql")]
macro_rules! not_a_copy {
    ($table:literal) => {
        concat!(" AND ", $table, ".kind IS NOT 1 ")
    };
}
#[cfg(not(feature = "promql"))]
macro_rules! not_a_copy {
    ($table:literal) => {
        " "
    };
}

/// The columns of [`Event`], from `health_log hl`, `health_log_detail hld` and `alert_hash ah`.
macro_rules! columns_of_event {
    () => {
        "hl.host_id, hld.alarm_id, hl.config_hash_id, hl.name, hl.chart, hl.chart_name, hl.chart_context, hl.exec, \
         hl.recipient, hl.units, hld.unique_id, hld.alarm_event_id, hld.updated_by_id, hld.updates_id, hld.when_key, \
         hld.duration, hld.non_clear_duration, hld.flags, hld.exec_run_timestamp, hld.delay_up_to_timestamp, hld.info, \
         hld.exec_code, hld.new_status, hld.old_status, hld.delay, hld.new_value, hld.old_value, hld.last_repeat, \
         hld.transition_id, hld.global_id, hld.summary, ah.source, ah.class, ah.component, ah.type"
    };
}
/// The first column after them.
const AFTER_EVENT: usize = 35;

use {columns_of_event, not_a_copy};

/// A UUID in a table.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Id {
    #[default]
    None,
    /// Something that is no UUID.
    Bad,
    Is([u8; 16]),
}

impl Id {
    fn read(row: &Row<'_>, column: usize) -> Self {
        match row.get_ref_unwrap(column) {
            ValueRef::Null => Self::None,
            ValueRef::Blob(bytes) => bytes.try_into().map_or(Self::Bad, Self::Is),
            // also a text of 16 bytes
            _ => Self::Bad,
        }
    }

    pub fn known(self) -> Option<[u8; 16]> {
        match self {
            Self::Is(id) => Some(id),
            _ => None,
        }
    }
}

impl From<[u8; 16]> for Id {
    fn from(id: [u8; 16]) -> Self {
        Self::Is(id)
    }
}

/// An event of an alert, with what the tables have of the alert and of its rule. Times are in seconds. A missing number is 0. A text
/// is `None` if there is none, and bytes, since collectors send some of them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Event<'a> {
    pub node: Id,
    /// The number of the alert on its node.
    pub alert: i64,
    /// The rule of the alert.
    pub rule: Id,
    pub name: Option<&'a [u8]>,
    pub chart: Option<&'a [u8]>,
    pub chart_name: Option<&'a [u8]>,
    pub context: Option<&'a [u8]>,
    pub exec: Option<&'a [u8]>,
    pub recipient: Option<&'a [u8]>,
    pub units: Option<&'a [u8]>,
    /// The number of the event on its node.
    pub number: i64,
    /// The number of the event among those of its alert.
    pub of_alert: i64,
    /// The number of the event that came after it, or 0.
    pub replaced_by: i64,
    /// The number of the event that was before it, or 0.
    pub replaces: i64,
    pub when_s: i64,
    pub duration_s: i64,
    pub raised_for_s: i64,
    pub flags: i64,
    /// When its message was sent.
    pub sent_s: i64,
    /// When its message is due.
    pub due_s: i64,
    pub info: Option<&'a [u8]>,
    /// Of the script that sent its message.
    pub exit_code: i64,
    pub status: i64,
    pub old_status: i64,
    pub delay_s: i64,
    pub value: Option<f64>,
    pub old_value: Option<f64>,
    pub last_repeat_s: i64,
    pub transition: Id,
    /// Grows with the time, over all nodes.
    pub global: i64,
    pub summary: Option<&'a [u8]>,
    /// From where the rule is.
    pub source: Option<&'a [u8]>,
    pub class: Option<&'a [u8]>,
    pub component: Option<&'a [u8]>,
    pub kind: Option<&'a [u8]>,
}

impl<'a> Event<'a> {
    fn read(row: &'a Row<'_>) -> Self {
        let id = |column| Id::read(row, column);
        let text = |column| loose::text_of_c(row, column);
        let number = |column| loose::integer(row, column);
        // a zero has no sign: Protocol Buffers of other languages would write a -0.0, and ours do not
        let real = |column| (!is_null(row, column)).then(|| loose::real(row, column) + 0.0);
        Self {
            node: id(0),
            alert: number(1),
            rule: id(2),
            name: text(3),
            chart: text(4),
            chart_name: text(5),
            context: text(6),
            exec: text(7),
            recipient: text(8),
            units: text(9),
            number: number(10),
            of_alert: number(11),
            replaced_by: number(12),
            replaces: number(13),
            when_s: number(14),
            duration_s: number(15),
            raised_for_s: number(16),
            flags: number(17),
            sent_s: number(18),
            due_s: number(19),
            info: text(20),
            exit_code: number(21),
            status: number(22),
            old_status: number(23),
            delay_s: number(24),
            value: real(25),
            old_value: real(26),
            last_repeat_s: number(27),
            transition: Self::transition(row),
            global: Self::global(row),
            summary: text(30),
            source: text(31),
            class: text(32),
            component: text(33),
            kind: text(34),
        }
    }

    fn read_counted(row: &'a Row<'_>) -> Self {
        let text = |column| loose::text_of_c(row, column);
        Self {
            node: Id::read(row, 0),
            name: text(3),
            chart_name: text(5),
            context: text(6),
            recipient: text(8),
            status: loose::integer(row, 22),
            transition: Self::transition(row),
            global: Self::global(row),
            class: text(32),
            component: text(33),
            kind: text(34),
            ..Self::default()
        }
    }

    fn transition(row: &Row<'_>) -> Id {
        Id::read(row, 28)
    }

    fn global(row: &Row<'_>) -> i64 {
        loose::integer(row, 29)
    }
}

/// What changes of an event after it is stored.
#[derive(Clone, Copy, Debug)]
pub struct Change {
    pub number: i64,
    pub alert: i64,
    pub transition: [u8; 16],
    pub replaced_by: i64,
    pub flags: i64,
    pub sent_s: i64,
    pub exit_code: i64,
}

/// The last event of an alert.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LastEvent {
    pub number: i64,
    pub alert: i64,
    pub of_alert: i64,
    pub status: i64,
    pub transition: Id,
}

/// The end of an alert that is gone.
#[derive(Clone, Copy, Debug)]
pub struct End {
    /// The number of the new event.
    pub number: i64,
    pub transition: [u8; 16],
    pub status: i64,
    /// What the event before it gets too.
    pub flag: i64,
    pub now_us: i64,
    /// When Cloud hears of it. `None`: it does not.
    pub due_s: Option<i64>,
}

/// The highest numbers of a node.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Numbers {
    pub alert: i64,
    pub event: i64,
}

/// An alert that the log knows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Known {
    pub alert: i64,
    /// The highest [`Event::of_alert`] of its events. `None` if there is none.
    pub last_event: Option<i64>,
}

/// A rule of an alert, as it was when it had this id. The texts are bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rule<'a> {
    pub id: Id,
    /// The name of a rule for one chart.
    pub alarm: Option<&'a [u8]>,
    /// The name of a rule for all charts of a context.
    pub template: Option<&'a [u8]>,
    pub on: Option<&'a [u8]>,
    pub class: Option<&'a [u8]>,
    pub component: Option<&'a [u8]>,
    pub kind: Option<&'a [u8]>,
    pub os: Option<&'a [u8]>,
    pub hosts: Option<&'a [u8]>,
    pub plugin: Option<&'a [u8]>,
    pub module: Option<&'a [u8]>,
    pub charts: Option<&'a [u8]>,
    pub lookup: Option<&'a [u8]>,
    /// In seconds.
    pub every: Option<&'a [u8]>,
    pub units: Option<&'a [u8]>,
    pub green: Option<&'a [u8]>,
    pub red: Option<&'a [u8]>,
    pub families: Option<&'a [u8]>,
    pub calculation: Option<&'a [u8]>,
    pub warning: Option<&'a [u8]>,
    pub critical: Option<&'a [u8]>,
    pub exec: Option<&'a [u8]>,
    pub recipient: Option<&'a [u8]>,
    pub info: Option<&'a [u8]>,
    pub summary: Option<&'a [u8]>,
    pub delay: Option<&'a [u8]>,
    pub repeat: Option<&'a [u8]>,
    pub options: Option<&'a [u8]>,
    pub host_labels: Option<&'a [u8]>,
    pub chart_labels: Option<&'a [u8]>,
    pub source: Option<&'a [u8]>,
    pub update_every: i64,
    /// Whether it asks the stored data. If not, the columns of `query` can still have something: the API shows that, and Cloud is not
    /// told.
    pub has_query: bool,
    pub query: Query<'a>,
    pub comparison: i64,
    /// `None`: the condition is about something else than a number.
    pub operand: Option<f64>,
    pub condition: Option<&'a [u8]>,
    pub dimension_group: i64,
    pub data_source: i64,
}

/// What a rule asks of the stored data.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Query<'a> {
    pub after: i64,
    pub before: i64,
    pub options: i64,
    pub method: Option<&'a [u8]>,
    pub dimensions: Option<&'a [u8]>,
}

/// A text of SQLite from bytes that need not be UTF-8. NULL if there is none.
fn text(bytes: Option<&[u8]>) -> ValueRef<'_> {
    bytes.map_or(ValueRef::Null, ValueRef::Text)
}

impl Meta {
    /// Stores an event of a node. Its alert gets a row if it has none. `due_s`: when Cloud hears of the event, if there is no newer
    /// one of the alert. `None`: it does not.
    pub fn store_event(
        &self,
        node: &[u8; 16],
        event: &Event<'_>,
        due_s: Option<i64>,
    ) -> Result<(), Failure> {
        let transition = event.transition.known();
        self.write(|work| {
            let mut row = None;
            // A new alert has no latest event until that is stored, which is below.
            work.each(
                "INSERT INTO health_log (host_id, alarm_id, config_hash_id, name, chart, exec, recipient, units, \
                 chart_context, chart_name) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (host_id, alarm_id) DO UPDATE SET alarm_id = excluded.alarm_id RETURNING health_log_id",
                params![
                    node,
                    event.alert,
                    event.rule.known(),
                    text(event.name),
                    text(event.chart),
                    text(event.exec),
                    text(event.recipient),
                    text(event.units),
                    text(event.context),
                    text(event.chart_name),
                ],
                |found| {
                    row = Some(loose::integer(found, 0));
                    true
                },
            )?;
            let row = row.ok_or(Failure::Failed)?;
            work.run(
                "INSERT INTO health_log_detail (health_log_id, unique_id, alarm_id, alarm_event_id, updated_by_id, \
                 updates_id, when_key, duration, non_clear_duration, flags, exec_run_timestamp, \
                 delay_up_to_timestamp, info, exec_code, new_status, old_status, delay, new_value, old_value, \
                 last_repeat, transition_id, global_id, summary) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    row,
                    event.number,
                    event.alert,
                    event.of_alert,
                    event.replaced_by,
                    event.replaces,
                    event.when_s,
                    event.duration_s,
                    event.raised_for_s,
                    event.flags,
                    event.sent_s,
                    event.due_s,
                    text(event.info),
                    event.exit_code,
                    event.status,
                    event.old_status,
                    event.delay_s,
                    event.value,
                    event.old_value,
                    event.last_repeat_s,
                    transition,
                    event.global,
                    text(event.summary),
                ],
            )?;
            // The latest event of an alert only moves forward. Its events can be stored out of order, since METASYNC stores those of
            // made and removed alerts and the health thread its own: an older one that comes later leaves it alone. A pointer to an
            // event that was cleaned up gives way. The numbers begin at the clock and have 32 bits, so this holds until about 2106.
            work.run(
                "UPDATE health_log SET last_transition_id = ?1, chart_name = ?2, config_hash_id = ?3 \
                 WHERE health_log_id = ?4 AND IFNULL((SELECT hld.unique_id FROM health_log_detail hld \
                 WHERE hld.transition_id = health_log.last_transition_id), 0) <= ?5",
                params![
                    transition,
                    text(event.chart_name),
                    event.rule.known(),
                    row,
                    event.number
                ],
            )?;
            let Some((due_s, transition)) = due_s.zip(transition) else {
                return Ok(());
            };
            // in the same transaction: Cloud is told of what is in the tables, and of nothing else
            let waiting = queues::Waiting {
                row,
                number: event.number,
                alert: event.alert,
                status: event.status,
                transition,
                due_s,
            };
            queues::queue(work, node, &waiting)
        })
    }

    /// Stores what has changed of an event.
    pub fn change_event(&self, change: &Change) -> Result<(), Failure> {
        self.write(|work| {
            work.run(
                "UPDATE health_log_detail SET updated_by_id = ?, flags = ?, exec_run_timestamp = ?, exec_code = ? \
                 WHERE unique_id = ? AND alarm_id = ? AND transition_id = ?",
                params![
                    change.replaced_by,
                    change.flags,
                    change.sent_s,
                    change.exit_code,
                    change.number,
                    change.alert,
                    change.transition,
                ],
            )
        })
    }

    /// The status in the newest event of an alert that has this flag, without the one with this number.
    pub fn status_of_event_with(
        &self,
        node: &[u8; 16],
        alert: i64,
        flag: i64,
        without: i64,
    ) -> Result<Option<i64>, Failure> {
        self.read(|work| {
            one(
                work,
                "SELECT hld.new_status FROM health_log hl, health_log_detail hld WHERE hl.host_id = ? \
                 AND hl.alarm_id = ? AND hld.unique_id != ? AND hld.flags & ? \
                 AND hl.health_log_id = hld.health_log_id ORDER BY hld.unique_id DESC LIMIT 1",
                params![node, alert, without, flag],
                |row| loose::integer(row, 0),
            )
        })
    }

    /// Deletes the events of a node that began before `before_s` and were replaced, or are only reminders. The latest one of an
    /// alert stays, however old it is.
    pub fn clean_events(&self, node: &[u8; 16], before_s: i64) -> Result<(), Failure> {
        self.write(|work| {
            // An alert whose first event is not stored yet has no latest one, and a NULL in a `NOT IN` list would make it match
            // nothing. No later event updates a reminder, which has a `last_repeat`: only the latest one is kept.
            work.run(
                "DELETE FROM health_log_detail WHERE health_log_id IN \
                 (SELECT health_log_id FROM health_log WHERE host_id = ?1) AND when_key < ?2 \
                 AND (updated_by_id <> 0 OR last_repeat <> 0) AND transition_id NOT IN \
                 (SELECT last_transition_id FROM health_log hl WHERE hl.host_id = ?1 AND hl.last_transition_id IS NOT NULL)",
                params![node, before_s],
            )
        })
    }

    /// The ids and names of all nodes.
    pub fn nodes(&self, mut visit: impl FnMut(Id, Option<&[u8]>)) -> Result<(), Failure> {
        self.read(|work| {
            work.each("SELECT host_id, hostname FROM host", [], |row| {
                visit(Id::read(row, 0), loose::text_of_c(row, 1));
                true
            })
        })
    }

    /// Deletes the alerts of a node whose chart is not in the database any more.
    pub fn delete_alerts_without_chart(&self, node: &[u8; 16]) -> Result<(), Failure> {
        self.write(|work| {
            // A chart without a name leaves all alerts of its node: `NOT IN` a list with a NULL is never true.
            work.run(
                concat!(
                    "DELETE FROM health_log WHERE host_id = ?1 AND chart NOT IN \
                     (SELECT type||'.'||id FROM chart WHERE host_id = ?1)",
                    not_a_copy!("health_log")
                ),
                [node],
            )
        })
    }

    /// The last event of each alert of a node, until `visit` says `false`.
    pub fn last_events(
        &self,
        node: &[u8; 16],
        mut visit: impl FnMut(LastEvent) -> bool,
    ) -> Result<(), Failure> {
        self.read(|work| {
            work.each(
                concat!(
                    "SELECT hld.new_status, hld.unique_id, hld.alarm_id, hld.alarm_event_id, hld.transition_id \
                     FROM health_log hl, health_log_detail hld \
                     WHERE hl.host_id = ? AND hl.last_transition_id = hld.transition_id",
                    not_a_copy!("hl"),
                ),
                [node],
                |row| {
                    visit(LastEvent {
                        status: loose::integer(row, 0),
                        number: loose::integer(row, 1),
                        alert: loose::integer(row, 2),
                        of_alert: loose::integer(row, 3),
                        transition: Id::read(row, 4),
                    })
                },
            )
        })
    }

    /// The highest number of an event of a node, 0 if there is none.
    pub fn last_event_number(&self, node: &[u8; 16]) -> Result<i64, Failure> {
        let number = self.read(|work| {
            one(
                work,
                "SELECT MAX(hld.unique_id) FROM health_log_detail hld, health_log hl \
                 WHERE hl.host_id = ? AND hl.health_log_id = hld.health_log_id",
                [node],
                |row| loose::integer(row, 0),
            )
        });
        number.map(Option::unwrap_or_default)
    }

    /// Ends an alert of which only the log is left, with an event that has the texts of the last one.
    pub fn end_alert(&self, node: &[u8; 16], last: &LastEvent, end: &End) -> Result<(), Failure> {
        let Some(before) = last.transition.known() else {
            return Ok(());
        };
        let now_s = end.now_us / 1_000_000;
        self.write(|work| {
            let mut row = None;
            work.each(
                "INSERT INTO health_log_detail (health_log_id, unique_id, alarm_id, alarm_event_id, updated_by_id, \
                 updates_id, when_key, duration, non_clear_duration, flags, exec_run_timestamp, \
                 delay_up_to_timestamp, info, exec_code, new_status, old_status, delay, new_value, old_value, \
                 last_repeat, transition_id, global_id, summary) \
                 SELECT health_log_id, ?1, ?2, ?3, 0, ?4, ?5, 0, 0, flags, exec_run_timestamp, ?5, info, exec_code, ?6, \
                 new_status, delay, NULL, new_value, 0, ?7, ?8, summary FROM health_log_detail \
                 WHERE unique_id = ?4 AND transition_id = ?9 RETURNING health_log_id",
                params![
                    end.number,
                    last.alert,
                    last.of_alert + 1,
                    last.number,
                    now_s,
                    end.status,
                    end.transition,
                    end.now_us,
                    before,
                ],
                |found| {
                    row = Some(loose::integer(found, 0));
                    true
                },
            )?;
            let Some(row) = row else { return Ok(()) };
            work.run(
                "UPDATE health_log_detail SET flags = flags | ?, updated_by_id = ? WHERE unique_id = ? \
                 AND transition_id = ?",
                params![end.flag, end.number, last.number, before],
            )?;
            work.run(
                "UPDATE health_log SET last_transition_id = ? WHERE alarm_id = ? AND last_transition_id = ? \
                 AND host_id = ?",
                params![end.transition, last.alert, before, node],
            )?;
            let Some(due_s) = end.due_s else {
                return Ok(());
            };
            let waiting = queues::Waiting {
                row,
                number: end.number,
                alert: last.alert,
                status: end.status,
                transition: end.transition,
                due_s,
            };
            queues::queue(work, node, &waiting)
        })
    }

    /// The last event of each alert of a node whose rule is known, until `visit` says `false`.
    pub fn last_events_with_rule(
        &self,
        node: &[u8; 16],
        mut visit: impl FnMut(&Event<'_>) -> bool,
    ) -> Result<(), Failure> {
        self.read(|work| {
            work.each(
                concat!(
                    "SELECT ",
                    columns_of_event!(),
                    " FROM health_log hl, alert_hash ah, health_log_detail hld \
                     WHERE hl.config_hash_id = ah.hash_id AND hl.host_id = ? \
                     AND hl.last_transition_id = hld.transition_id",
                    not_a_copy!("hl"),
                ),
                [node],
                |row| visit(&Event::read(row)),
            )
        })
    }

    /// The highest numbers of a node, whether or not the rules are known. An Agent that did not know the alerts of `alerts.d` went on
    /// with their numbers, which begin at `first_of_copies`.
    pub fn last_numbers(&self, node: &[u8; 16], first_of_copies: i64) -> Result<Numbers, Failure> {
        let numbers = self.read(|work| {
            one(
                work,
                concat!(
                    "SELECT (SELECT MAX(alarm_id) FROM health_log WHERE host_id = ?1 AND alarm_id < ?2",
                    not_a_copy!("health_log"),
                    "), (SELECT MAX(hld.unique_id) FROM health_log hl, health_log_detail hld WHERE hl.host_id = ?1 \
                     AND hl.health_log_id = hld.health_log_id",
                    not_a_copy!("hl"),
                    ")",
                ),
                params![node, first_of_copies],
                |row| Numbers {
                    alert: loose::integer(row, 0),
                    event: loose::integer(row, 1),
                },
            )
        });
        numbers.map(Option::unwrap_or_default)
    }

    /// The alert of a node with this chart and name.
    pub fn alert(
        &self,
        node: &[u8; 16],
        chart: &[u8],
        name: &[u8],
    ) -> Result<Option<Known>, Failure> {
        self.read(|work| {
            let known = one(
                work,
                concat!(
                    "SELECT alarm_id, health_log_id FROM health_log WHERE host_id = ? AND chart = ? AND name = ?",
                    not_a_copy!("health_log"),
                ),
                params![node, text(Some(chart)), text(Some(name))],
                |row| (loose::integer(row, 0), loose::integer(row, 1)),
            )?;
            let Some((alert, row)) = known else {
                return Ok(None);
            };
            let last_event = one(
                work,
                "SELECT MAX(alarm_event_id) FROM health_log_detail WHERE health_log_id = ? AND alarm_id = ?",
                [row, alert],
                |row| number_if_any(row, 0),
            );
            // without it the alert still keeps its number
            let last_event = last_event.ok().flatten().flatten();
            Ok(Some(Known { alert, last_event }))
        })
    }

    /// Gives the events of a node with a number above `after` to `visit`, the newest first, also those whose rule is not known any
    /// more. `chart`: only those of one chart.
    pub fn events(
        &self,
        node: &[u8; 16],
        after: i64,
        chart: Option<&[u8]>,
        most: u32,
        mut visit: impl FnMut(&Event<'_>),
    ) -> Result<(), Failure> {
        macro_rules! events {
            ($condition:literal) => {
                concat!(
                    "SELECT ",
                    columns_of_event!(),
                    " FROM health_log hl, health_log_detail hld LEFT JOIN alert_hash ah ON ah.hash_id = hl.config_hash_id \
                     WHERE hl.health_log_id = hld.health_log_id AND hl.host_id = ? AND hld.unique_id > ? ",
                    not_a_copy!("hl"),
                    $condition,
                    " ORDER BY hld.unique_id DESC LIMIT ?"
                )
            };
        }

        let visit = |row: &Row<'_>| {
            visit(&Event::read(row));
            true
        };
        self.read(|work| match chart {
            None => work.each(events!(""), params![node, after, most], visit),
            Some(_) => work.each(
                events!("AND hl.chart = ?"),
                params![node, after, text(chart), most],
                visit,
            ),
        })
    }

    /// Stores a rule, in the place of one with its id.
    pub fn store_rule(&self, rule: &Rule<'_>, now_s: i64) -> Result<(), Failure> {
        let query = rule.has_query.then_some(rule.query);
        self.write(|work| {
            // the table has more columns, which older Agents wrote
            work.run(
                "INSERT OR REPLACE INTO alert_hash (hash_id, date_updated, alarm, template, on_key, class, component, type, \
                 every, units, calc, warn, crit, exec, to_key, info, delay, options, repeat, host_labels, \
                 p_db_lookup_dimensions, p_db_lookup_method, p_db_lookup_options, p_db_lookup_after, \
                 p_db_lookup_before, p_update_every, source, chart_labels, summary, time_group_condition, \
                 time_group_value, time_group_options, dims_group, data_source) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    rule.id.known(),
                    now_s,
                    text(rule.alarm),
                    text(rule.template),
                    text(rule.on),
                    text(rule.class),
                    text(rule.component),
                    text(rule.kind),
                    rule.update_every,
                    text(rule.units),
                    text(rule.calculation),
                    text(rule.warning),
                    text(rule.critical),
                    text(rule.exec),
                    text(rule.recipient),
                    text(rule.info),
                    text(rule.delay),
                    text(rule.options),
                    text(rule.repeat),
                    text(rule.host_labels),
                    text(query.and_then(|query| query.dimensions)),
                    text(query.and_then(|query| query.method)),
                    query.map(|query| query.options),
                    query.map(|query| query.after),
                    query.map(|query| query.before),
                    rule.update_every,
                    text(rule.source),
                    text(rule.chart_labels),
                    text(rule.summary),
                    rule.comparison,
                    rule.operand,
                    text(rule.condition),
                    rule.dimension_group,
                    rule.data_source,
                ],
            )
        })
    }

    /// The rule with this id. `with_copies`: also one of `alerts.d`.
    pub fn rule<T>(
        &self,
        id: &[u8; 16],
        with_copies: bool,
        read: impl Fn(&Rule<'_>) -> T,
    ) -> Result<Option<T>, Failure> {
        macro_rules! rule {
            ($condition:expr) => {
                concat!(
                    "SELECT hash_id, alarm, template, on_key, class, component, type, os, hosts, plugin, module, charts, \
                     lookup, every, units, green, red, families, calc, warn, crit, exec, to_key, info, summary, delay, \
                     repeat, options, host_labels, chart_labels, source, p_update_every, p_db_lookup_after <> '', \
                     p_db_lookup_after, p_db_lookup_before, p_db_lookup_options, p_db_lookup_method, \
                     p_db_lookup_dimensions, time_group_condition, time_group_value, time_group_options, dims_group, \
                     data_source FROM alert_hash ah WHERE ah.hash_id = ?",
                    $condition
                )
            };
        }

        let sql = match with_copies {
            true => rule!(""),
            false => rule!(not_a_copy!("ah")),
        };
        self.read(|work| one(work, sql, [id], |row| read(&Rule::read(row))))
    }
}

impl<'a> Rule<'a> {
    fn read(row: &'a Row<'_>) -> Self {
        let text = |column| loose::text_of_c(row, column);
        let number = |column| loose::integer(row, column);
        Self {
            id: Id::read(row, 0),
            alarm: text(1),
            template: text(2),
            on: text(3),
            class: text(4),
            component: text(5),
            kind: text(6),
            os: text(7),
            hosts: text(8),
            plugin: text(9),
            module: text(10),
            charts: text(11),
            lookup: text(12),
            every: text(13),
            units: text(14),
            green: text(15),
            red: text(16),
            families: text(17),
            calculation: text(18),
            warning: text(19),
            critical: text(20),
            exec: text(21),
            recipient: text(22),
            info: text(23),
            summary: text(24),
            delay: text(25),
            repeat: text(26),
            options: text(27),
            host_labels: text(28),
            chart_labels: text(29),
            source: text(30),
            update_every: number(31),
            has_query: number(32) != 0,
            query: Query {
                after: number(33),
                before: number(34),
                options: number(35),
                method: text(36),
                dimensions: text(37),
            },
            comparison: number(38),
            operand: (!is_null(row, 39)).then(|| loose::real(row, 39)),
            condition: text(40),
            dimension_group: number(41),
            data_source: number(42),
        }
    }
}

fn is_null(row: &Row<'_>, column: usize) -> bool {
    matches!(row.get_ref_unwrap(column), ValueRef::Null)
}

fn number_if_any(row: &Row<'_>, column: usize) -> Option<i64> {
    (!is_null(row, column)).then(|| loose::integer(row, column))
}

/// The last row of an answer, which has one or none.
fn one<T>(
    work: &Work<'_>,
    sql: &'static str,
    values: impl rusqlite::Params,
    read: impl Fn(&Row<'_>) -> T,
) -> Result<Option<T>, Failure> {
    let mut found = None;
    work.each(sql, values, |row| {
        found = Some(read(row));
        true
    })?;
    Ok(found)
}

#[cfg(test)]
mod tests;
