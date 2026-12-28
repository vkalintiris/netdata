// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v1/alarms`, `/api/v1/alarms_values` and `/api/v1/alarm_log`.

use super::Sink;
use crate::configuration::Identified;
use crate::engine::{Flags, Status};
use crate::expression::Expression;
use crate::json::Json;
use crate::log::flags;
use crate::message::edit_command;
use crate::rule::Rule;

/// What a list of alerts says of its node.
pub struct Head<'a> {
    pub name: &'a [u8],
    /// The number of the last entry of its log.
    pub last_entry: u32,
    /// It may have alerts.
    pub is_on: bool,
    pub now: i64,
}

/// The expressions of a rule with all their parentheses. Empty if there is none, or if it cannot be used.
pub struct Printed {
    calculation: Vec<u8>,
    warning: Vec<u8>,
    critical: Vec<u8>,
}

impl Printed {
    pub fn of(rule: &Rule) -> Self {
        let print = |expression: &Option<Expression>| {
            let source = expression.as_ref().map_or(&b""[..], Expression::source);
            let parsed = Expression::parse_and_print(source);
            parsed.map(|(_, printed)| printed).unwrap_or_default()
        };
        Self {
            calculation: print(&rule.calculation),
            warning: print(&rule.warning),
            critical: print(&rule.critical),
        }
    }
}

/// An alert as it is now. Its times are shown without a sign: one that is before 1970 is a huge number, as in C.
pub struct Alert<'a> {
    pub number: u32,
    pub rule: &'a Identified,
    pub printed: &'a Printed,
    /// The id of its chart.
    pub chart: &'a [u8],
    pub units: &'a [u8],
    pub summary: &'a [u8],
    pub info: &'a [u8],
    pub status: i32,
    pub flags: Flags,
    pub value: f64,
    /// The last change of the status.
    pub changed: i64,
    pub updated: i64,
    pub next: i64,
    /// The time that the last query was about.
    pub after: i64,
    pub before: i64,
    pub delay: i32,
    pub delay_until: i64,
    pub last_repeat: i64,
    pub repeats: u32,
}

/// The alerts of a node, one after the other.
pub struct Alarms<'a> {
    json: Json<'a>,
    /// Without all that a rule says.
    has_only_values: bool,
}

impl<'a> Alarms<'a> {
    pub fn begin(head: &Head<'_>, has_only_values: bool, sink: &'a mut Sink<'a>) -> Self {
        let mut json = Json::to(sink);
        json.begin(b'{');
        json.text("hostname", head.name);
        if !has_only_values {
            json.integer("latest_alarm_log_unique_id", head.last_entry);
            json.boolean("status", head.is_on);
            json.unsigned("now", head.now as u64);
        }
        json.open("alarms", b'{');
        Self {
            json,
            has_only_values,
        }
    }

    /// `value_text` is the value with its unit, as the badges write it.
    pub fn add(&mut self, alert: &Alert<'_>, value_text: impl FnOnce() -> Vec<u8>) {
        let name = &alert.rule.definition.rule.name;
        self.json.open([alert.chart, b".", name].concat(), b'{');
        if self.has_only_values {
            self.values(alert);
        } else {
            self.all(alert, &value_text());
        }
        self.json.close(b'}');
    }

    fn values(&mut self, alert: &Alert<'_>) {
        let json = &mut self.json;
        json.integer("id", alert.number);
        json.number("value", alert.value);
        json.unsigned("last_updated", alert.updated as u64);
        json.text("status", Status::name_of(alert.status));
    }

    fn all(&mut self, alert: &Alert<'_>, value_text: &[u8]) {
        let json = &mut self.json;
        let definition = &alert.rule.definition;
        let rule = &definition.rule;
        json.integer("id", alert.number);
        json.uuid("config_hash_id", alert.rule.hash);
        json.text("name", &rule.name);
        json.text("chart", alert.chart);
        json.text("class", or_unknown(&definition.class));
        json.text("component", or_unknown(&definition.component));
        json.text("type", or_unknown(&definition.kind));
        json.boolean("active", true);
        json.boolean("disabled", alert.flags.has(Flags::DISABLED));
        json.boolean("silenced", alert.flags.has(Flags::SILENCED));
        json.text("exec", &definition.exec);
        json.text("recipient", &definition.recipient);
        json.text("source", &alert.rule.place);
        json.text("units", alert.units);
        json.text("summary", alert.summary);
        json.text("info", alert.info);
        json.text("status", Status::name_of(alert.status));
        json.unsigned("last_status_change", alert.changed as u64);
        json.unsigned("last_updated", alert.updated as u64);
        json.unsigned("next_update", alert.next as u64);
        json.integer("update_every", rule.every);
        json.integer("delay_up_duration", rule.delay.up);
        json.integer("delay_down_duration", rule.delay.down);
        json.integer("delay_max_duration", rule.delay.max);
        json.number_of_six("delay_multiplier", rule.delay.multiplier);
        json.integer("delay", alert.delay);
        json.unsigned("delay_up_to_timestamp", alert.delay_until as u64);
        // these numbers have always been texts
        json.text("warn_repeat_every", rule.repeat.warning.to_string());
        json.text("crit_repeat_every", rule.repeat.critical.to_string());
        json.text("value_string", value_text);
        json.text("last_repeat", (alert.last_repeat as u64).to_string());
        json.integer("times_repeat", alert.repeats);
        if rule.no_clear_notification {
            json.boolean("no_clear_notification", true);
        }
        if rule.after != 0 {
            let lookup = &definition.lookup;
            if !lookup.dimensions.is_empty() {
                json.text("lookup_dimensions", &lookup.dimensions);
            }
            json.unsigned("db_after", alert.after as u64);
            json.unsigned("db_before", alert.before as u64);
            json.text("lookup_method", lookup.group.name());
            json.integer("lookup_after", rule.after);
            json.integer("lookup_before", rule.before);
            let options: Vec<_> = lookup.options.names().collect();
            json.text("lookup_options", options.join(" "));
        }
        let Printed {
            calculation,
            warning,
            critical,
        } = alert.printed;
        for (name, name_of_printed, expression, printed) in [
            ("calc", "calc_parsed", &rule.calculation, calculation),
            ("warn", "warn_parsed", &rule.warning, warning),
            ("crit", "crit_parsed", &rule.critical, critical),
        ] {
            if let Some(expression) = expression
                && !printed.is_empty()
            {
                json.text(name, expression.source());
                json.text(name_of_printed, printed);
            }
        }
        // they are numbers of the rule in expressions since long, and still names of the answer
        json.null("green");
        json.null("red");
        json.number("value", alert.value);
    }

    pub fn end(mut self) {
        self.json.close(b'}');
        self.json.close(b'}');
        self.json.end();
    }
}

fn or_unknown(text: &[u8]) -> &[u8] {
    if text.is_empty() { b"Unknown" } else { text }
}

/// What each entry of a log says of its node and of the Agent.
pub struct Node<'a> {
    pub name: &'a [u8],
    /// Its short name, and the seconds from UTC.
    pub timezone: &'a [u8],
    pub utc_offset: i32,
    /// For the alerts that name none.
    pub script: &'a [u8],
    pub recipient: &'a [u8],
    /// Of the Agent.
    pub user_directory: &'a [u8],
    pub registry_hostname: &'a [u8],
}

/// An entry of a log in the database. `None` is NULL there.
pub struct Entry<'a> {
    pub number: i64,
    pub alert: i64,
    /// Counts the events of the alert.
    pub event: i64,
    pub hash: Option<[u8; 16]>,
    pub transition: Option<[u8; 16]>,
    pub name: &'a [u8],
    pub chart: &'a [u8],
    pub context: &'a [u8],
    pub class: Option<&'a [u8]>,
    pub component: Option<&'a [u8]>,
    pub kind: Option<&'a [u8]>,
    /// Those of `log::flags`.
    pub flags: u32,
    pub sent_at: i64,
    pub exit_code: i32,
    pub exec: Option<&'a [u8]>,
    pub recipient: Option<&'a [u8]>,
    pub source: Option<&'a [u8]>,
    pub units: &'a [u8],
    pub when: i64,
    pub duration: i64,
    pub raised_for: i64,
    pub status: i32,
    pub old_status: i32,
    pub delay: i32,
    pub delay_until: i64,
    /// The numbers of the entries after and before it of the same alert.
    pub replaced_by: u32,
    pub replaces: u32,
    pub value: Option<Value>,
    pub old_value: Option<Value>,
    pub last_repeat: i64,
    pub summary: &'a [u8],
    pub info: &'a [u8],
}

/// A value, and how the badges write it with its unit.
pub struct Value {
    pub number: f64,
    pub text: Vec<u8>,
}

/// The log of a node, the newest entry first.
pub struct Log<'a> {
    json: Json<'a>,
    node: &'a Node<'a>,
}

impl<'a> Log<'a> {
    pub fn begin(node: &'a Node<'a>, sink: &'a mut Sink<'a>) -> Self {
        let mut json = Json::to(sink);
        json.begin_indented();
        Self { json, node }
    }

    pub fn add(&mut self, entry: &Entry<'_>) {
        let node = self.node;
        // the command says in which file and line a user edits the rule
        let command = match entry.source {
            Some(source) if !source.is_empty() => {
                edit_command(source, node.user_directory, node.registry_hostname)
            }
            _ => b"UNKNOWN=0=UNKNOWN".into(),
        };
        let json = &mut self.json;
        let has = |flag| entry.flags & flag != 0;
        let text_of = |value: &Option<Value>| match value {
            Some(value) => value.text.clone(),
            None => b"-".into(),
        };
        json.item(b'{');
        json.text("hostname", node.name);
        json.integer("utc_offset", node.utc_offset);
        json.text("timezone", node.timezone);
        json.integer("unique_id", entry.number);
        json.integer("alarm_id", entry.alert);
        json.integer("alarm_event_id", entry.event);
        for (name, id) in [
            ("config_hash_id", entry.hash),
            ("transition_id", entry.transition),
        ] {
            match id {
                Some(id) => json.uuid(name, id),
                None => json.text(name, ""),
            }
        }
        json.text("name", entry.name);
        json.text("chart", entry.chart);
        json.text("context", entry.context);
        json.text("class", entry.class.unwrap_or(b"Unknown"));
        json.text("component", entry.component.unwrap_or(b"Unknown"));
        json.text("type", entry.kind.unwrap_or(b"Unknown"));
        json.boolean("processed", has(flags::PROCESSED));
        json.boolean("updated", has(flags::UPDATED));
        json.integer("exec_run", entry.sent_at);
        json.boolean("exec_failed", has(flags::EXEC_FAILED));
        json.text("exec", entry.exec.unwrap_or(node.script));
        json.text("recipient", entry.recipient.unwrap_or(node.recipient));
        json.integer("exec_code", entry.exit_code);
        json.text("source", entry.source.unwrap_or(b"Unknown"));
        json.text("command", command);
        json.text("units", entry.units);
        json.integer("when", entry.when);
        json.integer("duration", entry.duration);
        json.integer("non_clear_duration", entry.raised_for);
        json.text("status", Status::name_of(entry.status));
        json.text("old_status", Status::name_of(entry.old_status));
        json.integer("delay", entry.delay);
        json.integer("delay_up_to_timestamp", entry.delay_until);
        json.integer("updated_by_id", entry.replaced_by);
        json.integer("updates_id", entry.replaces);
        json.text("value_string", text_of(&entry.value));
        json.text("old_value_string", text_of(&entry.old_value));
        json.integer("last_repeat", entry.last_repeat);
        json.boolean("silenced", has(flags::SILENCED));
        json.text("summary", entry.summary);
        json.text("info", entry.info);
        json.boolean("no_clear_notification", has(flags::NO_CLEAR_NOTIFICATION));
        for (name, value) in [("value", &entry.value), ("old_value", &entry.old_value)] {
            match value {
                Some(value) => json.number(name, value.number),
                None => json.null(name),
            }
        }
        json.close(b'}');
    }

    pub fn end(mut self) {
        self.json.close(b']');
        self.json.end();
    }
}
