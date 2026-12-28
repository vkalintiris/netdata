// SPDX-License-Identifier: GPL-3.0-or-later
//! What the Agent's log of the alerts says of each event, with fields for who searches it.

use netdata_health_engine::engine::Status;
use netdata_health_engine::log::{self, State, Texts};
use netdata_health_engine::message::as_c_prints;

use crate::entry::log as log_of_agent;
use crate::interface as c;
use netdata_agent::log::{self as agent_log, Field, Journal, Name, Priority};

/// What `journalctl` finds these lines by.
const MESSAGE_ID: [u8; 16] = 0x9ce0cb58_ab8b_44df_82c4_bf1ad9ee22de_u128.to_be_bytes();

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

    /// `more`: the fields that only one of the kinds has.
    fn write<'a>(&'a self, priority: Priority, text: &[u8], more: &[Field<'a>]) {
        let old_status = self.old_status.name().as_bytes();
        let fields = [
            Field::uuid(Name::MessageId, &MESSAGE_ID),
            Field::text(Name::NidlNode, self.node),
            Field::text(Name::NidlInstance, self.chart_name),
            Field::text(Name::NidlContext, self.context),
            Field::unsigned(Name::AlertId, self.alert.into()),
            Field::uuid(Name::AlertTransitionId, &self.transition),
            Field::text(Name::AlertName, self.name),
            Field::text(Name::AlertClass, self.class),
            Field::text(Name::AlertComponent, self.component),
            Field::text(Name::AlertType, self.kind),
            Field::text(Name::AlertRecipient, self.recipient),
            Field::text(Name::AlertUnits, self.units),
            Field::text(Name::AlertSummary, self.summary),
            Field::text(Name::AlertInfo, self.info),
            Field::real(Name::AlertValue, self.value),
            Field::real(Name::AlertValueOld, self.old_value),
            Field::text(Name::AlertStatus, self.status.name().as_bytes()),
            Field::text(Name::AlertStatusOld, old_status),
            Field::signed(Name::AlertDuration, self.duration),
        ];
        let fields: Vec<_> = fields.iter().chain(more).copied().collect();
        agent_log::record(Journal::Health, priority, text, &fields);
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

    let (priority, sign) = look(event.old_status, event.status);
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
    let exec = text(|texts| &texts.rule.definition.exec);
    let more = [
        Field::unsigned(Name::AlertUniqueId, entry.number.into()),
        // counts the events of the alert
        Field::unsigned(Name::AlertEventId, entry.event.into()),
        Field::uuid(Name::AlertConfigHash, &entry.hash),
        Field::text(Name::AlertExec, exec),
        Field::text(Name::AlertSource, exec),
        Field::signed(Name::ResponseCode, state.exit_code.into()),
        // when the message is due
        Field::unsigned(
            Name::AlertNotificationRealtimeUsec,
            (entry.due as u64).wrapping_mul(1_000_000),
        ),
    ];
    event.write(priority, &text_of_event, &more);
}

/// How important a change of an alert of `health.d` is, and the sign for it.
fn look(old: Status, new: Status) -> (Priority, &'static str) {
    match new {
        Status::Undefined if old >= Status::Clear => (Priority::Notice, "❓"),
        Status::Undefined => (Priority::Debug, "❓"),
        Status::Uninitialized => (Priority::Debug, "⏳"),
        Status::Removed => (Priority::Debug, "🚫"),
        Status::Clear if old == Status::Uninitialized => (Priority::Debug, "💚"),
        Status::Clear if old <= Status::Clear => (Priority::Info, "✅"),
        Status::Clear => (Priority::Notice, "💚"),
        Status::Warning if old <= Status::Warning => (Priority::Warning, "⚠️"),
        Status::Warning => (Priority::Info, "🔶"),
        Status::Critical => (Priority::Critical, "🔴"),
    }
}

/// Something is wrong with the rules of `alerts.d`, or with what they need.
pub fn error_of_rules(text: &str) {
    log_of_agent(Priority::Error, &[b"ALERT RULES: ", text.as_bytes()]);
}

/// An event of `alerts.d`, whose `node` is a GUID. `because` goes on with the sentence, or is empty.
pub fn of_rule(event: &Event<'_>, because: &str) {
    let known = c::node_of(event.node);
    let node = known.as_ref().map_or(event.node, |node| &node.name);
    let event = Event { node, ..*event };
    let priority = match event.status {
        Status::Critical => Priority::Critical,
        Status::Warning if event.is_rising() => Priority::Warning,
        Status::Warning => Priority::Info,
        _ => Priority::Notice,
    };
    let change = event.change(event.chart_name);
    let text = [&*change, because.as_bytes(), b".\n", event.summary].concat();
    event.write(priority, &text, &[]);
}
