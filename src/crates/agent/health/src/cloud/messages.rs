// SPDX-License-Identifier: GPL-3.0-or-later
//! Makes messages to Cloud from the tables.

use netdata_health_engine::cloud::{Definition, Entry, Snapshot, Status, sendable};
use netdata_health_engine::definition::Options;
use netdata_health_engine::log::flags;
use netdata_health_engine::message::edit_command;
use uuid::Uuid;

use super::Known;
use super::queues::Sent;
use crate::busy::Db;
use crate::host::Pinned;
use crate::node::in_words;
use crate::settings::Settings;
use crate::sql::{Id, Refused, Row, Value, each, each_while};

/// So many alerts are in one message of a snapshot, if there are as many.
const MOST_ALERTS: usize = 1000;

/// What `entry_of` reads. The version comes after it.
macro_rules! columns_of_entry {
    () => {
        "hld.unique_id, hl.config_hash_id, hld.when_key, hld.duration, hld.non_clear_duration, hld.flags, \
         hld.delay_up_to_timestamp, hl.name, hl.chart, hl.exec, hl.recipient, ah.source, hl.units, hld.info, hld.new_status, \
         hld.old_status, hld.delay, hld.new_value, hld.old_value, hld.last_repeat, hl.chart_context, hld.transition_id, \
         hld.alarm_event_id, hl.chart_name, hld.summary, "
    };
}

const SOURCE: usize = 11;
const UNITS: usize = 12;
const VERSION: usize = 25;

const SUBMITTED: &str = concat!(
    "SELECT ",
    columns_of_entry!(),
    "hld.when_key, hld.health_log_id, aq.sequence_id \
     FROM health_log hl, aclk_queue aq, alert_hash ah, health_log_detail hld \
     WHERE hld.unique_id = aq.unique_id AND hld.health_log_id = aq.health_log_id \
     AND hl.config_hash_id = ah.hash_id \
     AND hl.host_id = @host_id AND aq.host_id = hl.host_id AND hl.health_log_id = hld.health_log_id \
     ORDER BY aq.sequence_id ASC LIMIT ",
    most_events!()
);

/// One statement for the alerts and their number: other threads write to the tables between two.
const SNAPSHOT: &str = concat!(
    "WITH snapshot AS MATERIALIZED (SELECT ",
    columns_of_entry!(),
    "av.version \
     FROM health_log hl, alert_hash ah, health_log_detail hld, alert_version av \
     WHERE hl.config_hash_id = ah.hash_id \
     AND hl.host_id = @host_id AND hl.health_log_id = hld.health_log_id \
     AND hld.health_log_id = av.health_log_id AND av.unique_id = hld.unique_id AND av.status <> -2) \
     SELECT snapshot.*, COUNT(*) OVER () FROM snapshot"
);

const DEFINITION: &str = "SELECT alarm, template, on_key, class, type, component, os, hosts, plugin, module, charts, lookup, every, units, green, \
     red, calc, warn, crit, to_key, exec, delay, repeat, info, options, host_labels, p_update_every, chart_labels, summary, \
     p_db_lookup_after <> '', p_db_lookup_after, p_db_lookup_before, p_db_lookup_dimensions, p_db_lookup_method, \
     p_db_lookup_options FROM alert_hash WHERE hash_id = @hash_id";

/// An event in the queue to Cloud.
pub(super) struct Submitted {
    pub(super) event: Sent,
    /// The rule of its alert.
    pub(super) definition: Option<Id>,
    pub(super) message: Entry,
}

/// The first events in the queue to Cloud, the oldest first.
pub(super) fn submitted(node: Pinned<'_>, known: &Known) -> Vec<Submitted> {
    let writer = Writer::new(node, known);
    let mut events = Vec::new();
    // the log of the daemon has what went wrong
    let _ = node.health.with_database(|conn| {
        each(conn, SUBMITTED, &[Value::Id(node.id())], |row| {
            events.push(Submitted {
                event: Sent {
                    place: row.number(27),
                    entry: row.number(0),
                    version: row.number(VERSION),
                    status: row.number(14),
                    alert_row: row.number(26),
                },
                definition: row.id(1),
                message: writer.entry_of(row),
            });
        })
    });
    events
}

/// Gives all alerts that Cloud is to have to `send`, in as many messages as needed, until it says `false`. Returns whether that
/// was all of them. Without alerts there is one message, which is empty: Cloud drops what it has of the node.
pub(super) fn snapshot(
    node: Pinned<'_>,
    known: &Known,
    mut send: impl FnMut(&Snapshot) -> bool,
) -> bool {
    let writer = Writer::new(node, known);
    let mut message = Snapshot {
        node_id: known.id.clone(),
        claim_id: known.claim.clone(),
        snapshot_uuid: Uuid::new_v4().to_string().into(),
        chunk: 1,
        chunks: 1,
        ..Snapshot::default()
    };
    let mut send = |message: &mut Snapshot| {
        message.chunk_size = message.alarms.len() as u32;
        let is_taken = send(message);
        message.alarms.clear();
        message.chunk += 1;
        is_taken
    };
    let mut is_taken = true;
    let read = node.health.with_reader(|conn| {
        each_while(conn, SNAPSHOT, &[Value::Id(node.id())], |row| {
            let count = row.number(VERSION + 1) as usize;
            message.chunks = count.div_ceil(MOST_ALERTS) as u32;
            message.alarms.push(writer.entry_of(row));
            if message.alarms.len() == MOST_ALERTS {
                is_taken = send(&mut message);
            }
            is_taken
        })
    });
    let is_empty = message.chunk == 1 && message.alarms.is_empty();
    if read.is_ok() && is_taken && (is_empty || !message.alarms.is_empty()) {
        is_taken = send(&mut message);
    }
    read.is_ok() && is_taken
}

/// What the entries of a node have in common.
struct Writer<'a> {
    known: &'a Known,
    settings: &'a Settings,
    /// Empty until the settings count for the node.
    script: &'a [u8],
    own_registry_name: Vec<u8>,
}

impl<'a> Writer<'a> {
    fn new(node: Pinned<'a>, known: &'a Known) -> Self {
        let settings = &node.health.settings;
        Self {
            known,
            settings,
            script: if node.of.life.has_settings() {
                &settings.script
            } else {
                b""
            },
            own_registry_name: node.health.own_registry_name(),
        }
    }

    fn entry_of(&self, row: Row<'_>) -> Entry {
        let text = |column| row.text(column).to_vec();
        let flags = row.number(5) as u32;
        let status = |column| Status::of(row.number(column) as i32) as i32;
        Entry {
            node_id: self.known.id.clone(),
            claim_id: self.known.claim.clone(),
            chart: text(8),
            name: text(7),
            when: row.number(2) as u64,
            config_hash: id_text(row, 1),
            utc_offset: self.known.utc_offset,
            timezone: self.known.timezone.clone(),
            exec_path: match row.text(9) {
                b"" => self.script.into(),
                script => script.into(),
            },
            conf_source: text(SOURCE),
            command: self.command_of(row),
            duration: seconds(row.number(3)),
            non_clear_duration: seconds(row.number(4)),
            status: status(14),
            old_status: status(15),
            delay: row.number(16) as u64,
            delay_up_to_timestamp: row.number(6) as u64,
            last_repeat: row.number(19) as u64,
            silenced: flags & flags::SILENCED != 0 || row.text(10).starts_with(b"silent"),
            value_string: value_of(row, 17),
            old_value_string: value_of(row, 18),
            value: sendable(row.real(17)),
            old_value: sendable(row.real(18)),
            updated: flags & flags::UPDATED != 0,
            rendered_info: text(13),
            chart_context: text(20),
            event_id: row.number(22) as u64,
            transition_id: id_text(row, 21),
            chart_name: text(23),
            summary: text(24),
            alert_version: row.number(VERSION) as u64,
        }
    }

    /// With which a user edits the rule.
    fn command_of(&self, row: Row<'_>) -> Vec<u8> {
        if row.is_null(SOURCE) {
            return b"UNKNOWN=0=UNKNOWN".into();
        }
        edit_command(
            row.text(SOURCE),
            &self.settings.user_directory,
            &self.own_registry_name,
        )
    }
}

/// Empty if there is none.
fn id_text(row: Row<'_>, column: usize) -> Vec<u8> {
    match row.id(column) {
        Some(id) => Uuid::from_bytes(id).to_string().into(),
        None => {
            if !row.is_null(column) {
                tracing::error!(
                    "ACLK ALERT: Got invalid UUID blob at column {column}. Returning empty string."
                );
            }
            Vec::new()
        }
    }
}

fn seconds(duration: i64) -> u32 {
    u32::try_from(duration.max(0)).unwrap_or(u32::MAX)
}

/// In words, with its unit.
fn value_of(row: Row<'_>, column: usize) -> Vec<u8> {
    if row.is_null(column) {
        return b"-".into();
    }
    match row.real(column) {
        f64::INFINITY => b"infinite".into(),
        f64::NEG_INFINITY => b"-infinite".into(),
        value => in_words(value, row.text(UNITS)),
    }
}

pub(super) fn definition(conn: Db<'_>, hash: &Id) -> Result<Option<Definition>, Refused> {
    let mut definition = None;
    each(conn, DEFINITION, &[Value::Id(hash)], |row| {
        definition = Some(definition_of(row));
    })?;
    Ok(definition)
}

fn definition_of(row: Row<'_>) -> Definition {
    let text = |column| row.text(column).to_vec();
    // as SQLite does it for C
    let number = |column| row.number(column) as i32;
    let mut definition = Definition {
        alarm: text(0),
        template: text(1),
        on_chart: text(2),
        classification: text(3),
        r#type: text(4),
        component: text(5),
        os: text(6),
        hosts: text(7),
        plugin: text(8),
        module: text(9),
        charts: text(10),
        lookup: text(11),
        every: text(12),
        units: text(13),
        green: text(14),
        red: text(15),
        calculation_expr: text(16),
        warning_expr: text(17),
        critical_expr: text(18),
        recipient: text(19),
        exec: text(20),
        delay: text(21),
        repeat: text(22),
        info: text(23),
        options: text(24),
        host_labels: text(25),
        p_update_every: number(26),
        chart_labels: text(27),
        summary: text(28),
        ..Definition::default()
    };
    let has_lookup = number(29) != 0;
    if has_lookup {
        definition.p_db_lookup_after = number(30);
        definition.p_db_lookup_before = number(31);
        definition.p_db_lookup_dimensions = text(32);
        definition.p_db_lookup_method = text(33);
        definition.p_db_lookup_options = Options(i64::from(number(34)) as u64).text().into();
    }
    definition
}
