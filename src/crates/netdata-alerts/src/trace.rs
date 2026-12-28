// SPDX-License-Identifier: GPL-3.0-or-later
//! What the trace of a test has of these alerts, see `netdata_health::trace`.

use netdata_alert_rules::settings::Level;
use netdata_health::clocks;
use netdata_health::trace::{Record, name_of_node, number_of_rule_alert, without_directory};

use crate::definition::text_of;
use crate::transition::Transition;

/// Something in the rules is wrong.
pub(crate) fn problem(text: &str) {
    if let Some(mut record) = Record::new("alert_rule_problem") {
        record.text("text", without_directory(text.as_bytes()));
        record.end();
    }
}

/// The shell command that runs the notification script.
pub(crate) fn message(command: &[u8]) {
    if let Some(mut record) = Record::new("alert_rule_message") {
        record.integer("now", (clocks().0 / 1_000_000) as i64);
        record.text("command", command);
        record.end();
    }
}

pub(crate) fn transition(transition: &Transition) {
    let Some(mut record) = Record::new("alert_rule") else {
        return;
    };
    let Transition { place, message, .. } = transition;
    let level = |level| match level {
        Level::Clear => "clear",
        Level::Warning => "warning",
        Level::Critical => "critical",
    };
    let label = |name| text_of(&message.labels, name);
    let annotation = |name| text_of(&message.annotations, name);
    record.integer("now", message.time_ms / 1000);
    record.integer("a", number_of_rule_alert(message.alert));
    record.text("name", label("alertname"));
    if let Some(node) = name_of_node(place.node.as_bytes()) {
        record.text("node", node);
    }
    record.text("context", &place.context);
    record.text("chart", &place.chart);
    record.text("chart_name", &place.chart_name);
    record.text("from", level(message.from));
    record.text("to", level(message.to));
    record.text("because", transition.because());
    record.real("value", message.value.unwrap_or(f64::NAN));
    record.real("old_value", transition.old_value.unwrap_or(f64::NAN));
    record.integer("duration", transition.duration_ms / 1000);
    record.text("unit", &message.unit);
    record.text("summary", annotation("summary"));
    record.text("info", annotation("description"));
    record.text("recipient", message.notify.as_deref().unwrap_or_default());
    record.end();
}
