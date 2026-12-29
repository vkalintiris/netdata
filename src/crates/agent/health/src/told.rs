// SPDX-License-Identifier: GPL-3.0-or-later
//! What the log of the alerts says of each event, with fields for who searches it.

use netdata_health_engine::engine::Status;
use netdata_health_engine::log::{Event, State, Texts};
use netdata_health_engine::message::as_c_prints;
use uuid::Uuid;

/// What `journalctl` finds these lines by.
const MESSAGE_ID: &str = "9ce0cb58ab8b44df82c4bf1ad9ee22de";

/// How important an event is, by the names of the journal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Priority {
    Critical,
    Warning,
    Notice,
    Info,
    Debug,
}

/// An event of `health.d`, or a repetition of one.
pub(crate) fn of_entry(node: &str, entry: &Event, state: &State) {
    let shown = String::from_utf8_lossy;
    let texts = state.texts.as_deref();
    let text = |get: for<'a> fn(&'a Texts) -> &'a [u8]| shown(texts.map_or(&b""[..], get));
    let (name, chart) = (shown(&entry.name), shown(&entry.chart));
    let (old_status, status) = (entry.old_status.name(), entry.status.name());
    let (units, info) = (text(|texts| &texts.units), text(|texts| &texts.info));
    let exec = text(|texts| &texts.rule.definition.exec);

    let (priority, sign) = look(entry.old_status, entry.status);
    let direction = if entry.old_status < entry.status {
        "raised"
    } else {
        "lowered"
    };
    let [old_value, value] = [entry.old_value, entry.value].map(|value| as_c_prints(value, 6));
    let message = format!(
        "ALERT '{name}' of '{chart}' on node '{node}', {direction} from {old_status} to {status}.\n\
         {sign} {info} on {node}.\n\
         {node}:{chart}:{name} value got from {old_value} {units}, to {value} {units}."
    );

    // the level of a line is part of the place in the code
    macro_rules! write {
        ($write:ident, $priority:literal) => {
            tracing::$write!(
                source = "health",
                priority = $priority,
                msg_id = MESSAGE_ID,
                node,
                instance = &*text(|texts| &texts.chart_name),
                context = &*text(|texts| &texts.context),
                alert_id = entry.alert,
                alert_unique_id = entry.number,
                // counts the events of the alert
                alert_event_id = entry.event,
                alert_transition_id = %Uuid::from_bytes(entry.transition),
                alert_config = %Uuid::from_bytes(entry.hash),
                alert = &*name,
                alert_class = &*text(|texts| &texts.rule.definition.class),
                alert_component = &*text(|texts| &texts.rule.definition.component),
                alert_type = &*text(|texts| &texts.rule.definition.kind),
                alert_exec = &*exec,
                alert_recipient = &*text(|texts| &texts.rule.definition.recipient),
                alert_units = &*units,
                alert_summary = &*text(|texts| &texts.summary),
                alert_info = &*info,
                alert_value = entry.value,
                alert_value_old = entry.old_value,
                alert_status = status,
                alert_status_old = old_status,
                alert_duration = entry.duration,
                code = state.exit_code,
                // when the message is due
                alert_notification_timestamp = (entry.due as u64).wrapping_mul(1_000_000),
                "{message}"
            )
        };
    }
    match priority {
        Priority::Critical => write!(error, "critical"),
        Priority::Warning => write!(warn, "warning"),
        Priority::Notice => write!(info, "notice"),
        Priority::Info => write!(info, "info"),
        Priority::Debug => write!(debug, "debug"),
    }
}

/// How important a change of an alert is, and the sign for it.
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
