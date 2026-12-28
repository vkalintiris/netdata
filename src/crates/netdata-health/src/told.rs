// SPDX-License-Identifier: GPL-3.0-or-later
//! What the Agent's log of the alerts says of each event, with fields for who searches it.

use netdata_health_engine::engine::Status;
use netdata_health_engine::log::{self, State, Texts};
use netdata_health_engine::message::as_c_prints;

use crate::entry::log as log_of_agent;
use crate::interface::{self as c, Bytes, Line, OnlyOfHealthD, Severity};

/// An event of an alert, of `health.d` or `alerts.d`.
pub struct Event<'a> {
    pub node: &'a [u8],
    pub alert: u32,
    pub transition: [u8; 16],
    pub name: &'a [u8],
    pub chart_name: &'a [u8],
    pub context: &'a [u8],
    pub class: &'a [u8],
    pub component: &'a [u8],
    pub kind: &'a [u8],
    pub recipient: &'a [u8],
    pub units: &'a [u8],
    pub summary: &'a [u8],
    pub info: &'a [u8],
    pub old_status: Status,
    pub status: Status,
    pub old_value: f64,
    pub value: f64,
    /// Seconds with the old status.
    pub duration: i64,
}

impl Event<'_> {
    fn is_rising(&self) -> bool {
        self.old_status < self.status
    }

    /// How the text of each event begins.
    fn change(&self, chart: &[u8]) -> Vec<u8> {
        let direction = if self.is_rising() {
            "raised"
        } else {
            "lowered"
        };
        [
            b"ALERT '",
            self.name,
            b"' of '",
            chart,
            b"' on node '",
            self.node,
            b"', ",
            direction.as_bytes(),
            b" from ",
            self.old_status.name().as_bytes(),
            b" to ",
            self.status.name().as_bytes(),
        ]
        .concat()
    }

    fn write(&self, severity: Severity, text: &[u8], only_of_health_d: Option<OnlyOfHealthD>) {
        let line = Line {
            severity,
            text: Bytes::of(text),
            node: Bytes::of(self.node),
            alert: self.alert,
            transition: self.transition,
            name: Bytes::of(self.name),
            chart_name: Bytes::of(self.chart_name),
            context: Bytes::of(self.context),
            class: Bytes::of(self.class),
            component: Bytes::of(self.component),
            r#type: Bytes::of(self.kind),
            recipient: Bytes::of(self.recipient),
            units: Bytes::of(self.units),
            summary: Bytes::of(self.summary),
            info: Bytes::of(self.info),
            old_status: Bytes::of(self.old_status.name().as_bytes()),
            status: Bytes::of(self.status.name().as_bytes()),
            old_value: self.old_value,
            value: self.value,
            duration: self.duration,
            is_of_health_d: only_of_health_d.is_some(),
            only_of_health_d: only_of_health_d.unwrap_or_default(),
        };
        // SAFETY: all texts are valid for the call.
        unsafe { c::nd_health_log_event(&line) }
    }
}

/// An event of `health.d`, or a repetition of one.
pub(crate) fn of_entry(node: &[u8], entry: &log::Event, state: &State) {
    let texts = state.texts.as_deref();
    let text = |get: for<'a> fn(&'a Texts) -> &'a [u8]| texts.map_or(&b""[..], get);
    let event = Event {
        node,
        alert: entry.alert,
        transition: entry.transition,
        name: &entry.name,
        chart_name: text(|texts| &texts.chart_name),
        context: text(|texts| &texts.context),
        class: text(|texts| &texts.rule.definition.class),
        component: text(|texts| &texts.rule.definition.component),
        kind: text(|texts| &texts.rule.definition.kind),
        recipient: text(|texts| &texts.rule.definition.recipient),
        units: text(|texts| &texts.units),
        summary: text(|texts| &texts.summary),
        info: text(|texts| &texts.info),
        old_status: entry.old_status,
        status: entry.status,
        old_value: entry.old_value,
        value: entry.value,
        duration: entry.duration,
    };

    let (severity, sign) = look(event.old_status, event.status);
    let [old_value, value] = [event.old_value, event.value].map(|value| as_c_prints(value, 6));
    let text_of_event = [
        &*event.change(&entry.chart),
        b".\n",
        sign.as_bytes(),
        b" ",
        event.info,
        b" on ",
        node,
        b".\n",
        node,
        b":",
        &entry.chart,
        b":",
        &entry.name,
        b" value got from ",
        old_value.as_bytes(),
        b" ",
        event.units,
        b", to ",
        value.as_bytes(),
        b" ",
        event.units,
        b".",
    ]
    .concat();
    let more = OnlyOfHealthD {
        number: entry.number,
        event: entry.event,
        hash: entry.hash,
        exec: Bytes::of(text(|texts| &texts.rule.definition.exec)),
        exit_code: state.exit_code,
        due: entry.due,
    };
    event.write(severity, &text_of_event, Some(more));
}

/// How important a change of an alert of `health.d` is, and the sign for it.
fn look(old: Status, new: Status) -> (Severity, &'static str) {
    match new {
        Status::Undefined if old >= Status::Clear => (Severity::Notice, "❓"),
        Status::Undefined => (Severity::Debug, "❓"),
        Status::Uninitialized => (Severity::Debug, "⏳"),
        Status::Removed => (Severity::Debug, "🚫"),
        Status::Clear if old == Status::Uninitialized => (Severity::Debug, "💚"),
        Status::Clear if old <= Status::Clear => (Severity::Info, "✅"),
        Status::Clear => (Severity::Notice, "💚"),
        Status::Warning if old <= Status::Warning => (Severity::Warning, "⚠️"),
        Status::Warning => (Severity::Info, "🔶"),
        Status::Critical => (Severity::Critical, "🔴"),
    }
}

/// Something is wrong with the rules of `alerts.d`, or with what they need.
pub fn error_of_rules(text: &str) {
    log_of_agent(Severity::Error, &[b"ALERT RULES: ", text.as_bytes()]);
}

/// An event of `alerts.d`, whose `node` is a GUID. `because` goes on with the sentence, or is empty.
pub fn of_rule(event: &Event<'_>, because: &str) {
    let known = c::node_of(event.node);
    let node = known.as_ref().map_or(event.node, |node| &node.name);
    let event = Event { node, ..*event };
    let severity = match event.status {
        Status::Critical => Severity::Critical,
        Status::Warning if event.is_rising() => Severity::Warning,
        Status::Warning => Severity::Info,
        _ => Severity::Notice,
    };
    let change = event.change(event.chart_name);
    let text = [&*change, because.as_bytes(), b".\n", event.summary].concat();
    event.write(severity, &text, None);
}
