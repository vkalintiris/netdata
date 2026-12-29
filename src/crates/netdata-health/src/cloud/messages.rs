// SPDX-License-Identifier: GPL-3.0-or-later
//! Makes messages to Cloud from the tables.

use netdata_agent::log::Priority;
use netdata_agent::value_in_words;
use netdata_database::health::{Event, Id, Rule, queues::Sent};
use netdata_database::meta;
use netdata_health_engine::cloud::{Definition, Entry, Snapshot, Status, sendable};
use netdata_health_engine::definition::Options;
use netdata_health_engine::log::flags;
use netdata_health_engine::message::edit_command;
use uuid::Uuid;

use super::{Known, MOST_EVENTS};
use crate::entry::{self, Pinned};
use crate::messages::Sender;
use crate::settings;

/// So many alerts are in one message of a snapshot, if there are as many.
const MOST_ALERTS: usize = 1000;

/// An event in the queue to Cloud.
pub(super) struct Submitted {
    pub(super) event: Sent,
    /// The rule of its alert.
    pub(super) definition: Option<[u8; 16]>,
    pub(super) message: Entry,
}

/// The first events in the queue to Cloud, the oldest first.
pub(super) fn submitted(node: Pinned<'_>, known: &Known) -> Vec<Submitted> {
    let writer = Writer::new(node, known);
    let mut events = Vec::new();
    // the log has what does not work
    let _ = meta::of_agent().and_then(|it| {
        it.submitted_events(node.id(), MOST_EVENTS, |sent, event| {
            events.push(Submitted {
                event: *sent,
                definition: event.rule.known(),
                message: writer.entry_of(event, sent.version),
            });
        })
    });
    super::pause();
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
    let is_read = meta::of_agent().and_then(|it| {
        it.alerts_for_cloud(node.id(), |event, version, count| {
            message.chunks = (count as usize).div_ceil(MOST_ALERTS) as u32;
            message.alarms.push(writer.entry_of(event, version));
            if message.alarms.len() == MOST_ALERTS {
                is_taken = send(&mut message);
            }
            is_taken
        })
    });
    let is_read = is_read.is_ok();
    let is_empty = message.chunk == 1 && message.alarms.is_empty();
    if is_read && is_taken && (is_empty || !message.alarms.is_empty()) {
        is_taken = send(&mut message);
    }
    is_read && is_taken
}

/// What the entries of a node have in common.
struct Writer<'a> {
    known: &'a Known,
    script: &'static [u8],
    sender: Sender,
}

impl<'a> Writer<'a> {
    fn new(node: Pinned<'_>, known: &'a Known) -> Self {
        Self {
            known,
            script: settings::script_of(node.of.life.has_settings()),
            sender: Sender::of(node.host()),
        }
    }

    fn entry_of(&self, event: &Event<'_>, version: i64) -> Entry {
        let flags = event.flags as u32;
        let status = |status| Status::of(status as i32) as i32;
        Entry {
            node_id: self.known.id.clone(),
            claim_id: self.known.claim.clone(),
            chart: owned(event.chart),
            name: owned(event.name),
            when: event.when_s as u64,
            config_hash: id_text(event.rule, "rule"),
            utc_offset: self.known.utc_offset,
            timezone: self.known.timezone.clone(),
            exec_path: event
                .exec
                .filter(|script| !script.is_empty())
                .unwrap_or(self.script)
                .into(),
            conf_source: owned(event.source),
            command: self.command_of(event.source),
            duration: seconds(event.duration_s),
            non_clear_duration: seconds(event.raised_for_s),
            status: status(event.status),
            old_status: status(event.old_status),
            delay: event.delay_s as u64,
            delay_up_to_timestamp: event.due_s as u64,
            last_repeat: event.last_repeat_s as u64,
            silenced: flags & flags::SILENCED != 0
                || event.recipient.unwrap_or_default().starts_with(b"silent"),
            value_string: value_of(event.value, event.units),
            old_value_string: value_of(event.old_value, event.units),
            value: sendable(event.value.unwrap_or_default()),
            old_value: sendable(event.old_value.unwrap_or_default()),
            updated: flags & flags::UPDATED != 0,
            rendered_info: owned(event.info),
            chart_context: owned(event.context),
            event_id: event.of_alert as u64,
            transition_id: id_text(event.transition, "transition"),
            chart_name: owned(event.chart_name),
            summary: owned(event.summary),
            alert_version: version as u64,
        }
    }

    /// With which a user edits the rule.
    fn command_of(&self, source: Option<&[u8]>) -> Vec<u8> {
        let Some(source) = source else {
            return b"UNKNOWN=0=UNKNOWN".into();
        };
        let sender = &self.sender;
        edit_command(source, sender.user_directory, &sender.own_registry_hostname)
    }
}

fn owned(text: Option<&[u8]>) -> Vec<u8> {
    text.unwrap_or_default().into()
}

/// Empty if there is none.
fn id_text(id: Id, of: &str) -> Vec<u8> {
    match id {
        Id::Is(id) => Uuid::from_bytes(id).to_string().into(),
        Id::None => Vec::new(),
        Id::Bad => {
            let what =
                format!("ACLK ALERT: a UUID is not valid, that of the {of}. It is left out.");
            entry::log(Priority::Error, &[what.as_bytes()]);
            Vec::new()
        }
    }
}

fn seconds(duration: i64) -> u32 {
    u32::try_from(duration.max(0)).unwrap_or(u32::MAX)
}

/// In words, with its unit.
fn value_of(value: Option<f64>, units: Option<&[u8]>) -> Vec<u8> {
    match value {
        None => b"-".into(),
        Some(f64::INFINITY) => b"infinite".into(),
        Some(f64::NEG_INFINITY) => b"-infinite".into(),
        Some(value) => value_in_words(value, units.unwrap_or_default()),
    }
}

pub(super) fn definition(hash: &[u8; 16]) -> Option<Definition> {
    let found = meta::of_agent().and_then(|it| it.rule(hash, true, definition_of));
    found.ok().flatten()
}

fn definition_of(rule: &Rule<'_>) -> Definition {
    let mut definition = Definition {
        alarm: owned(rule.alarm),
        template: owned(rule.template),
        on_chart: owned(rule.on),
        classification: owned(rule.class),
        r#type: owned(rule.kind),
        component: owned(rule.component),
        os: owned(rule.os),
        hosts: owned(rule.hosts),
        plugin: owned(rule.plugin),
        module: owned(rule.module),
        charts: owned(rule.charts),
        lookup: owned(rule.lookup),
        every: owned(rule.every),
        units: owned(rule.units),
        green: owned(rule.green),
        red: owned(rule.red),
        calculation_expr: owned(rule.calculation),
        warning_expr: owned(rule.warning),
        critical_expr: owned(rule.critical),
        recipient: owned(rule.recipient),
        exec: owned(rule.exec),
        delay: owned(rule.delay),
        repeat: owned(rule.repeat),
        info: owned(rule.info),
        options: owned(rule.options),
        host_labels: owned(rule.host_labels),
        p_update_every: rule.update_every as i32,
        chart_labels: owned(rule.chart_labels),
        summary: owned(rule.summary),
        ..Definition::default()
    };
    if rule.has_query {
        let query = &rule.query;
        definition.p_db_lookup_after = query.after as i32;
        definition.p_db_lookup_before = query.before as i32;
        definition.p_db_lookup_dimensions = owned(query.dimensions);
        definition.p_db_lookup_method = owned(query.method);
        let options = i64::from(query.options as i32) as u64;
        definition.p_db_lookup_options = Options(options).text().into();
    }
    definition
}
