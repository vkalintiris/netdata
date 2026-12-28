// SPDX-License-Identifier: GPL-3.0-or-later
//! Sends the messages with `alarm-notify.sh`, or with the script of the user.
use crate::{
    definition::text_of,
    files::DASHBOARD,
    interface as c,
    mail::{Post, Told},
    transition::Transition,
};
use netdata_alert_rules::{engine::Reason, settings::Level};
use netdata_health::{
    messages::{Sender, time_limit, value_text},
    scripts::{self, Progress, STOPPED},
};
use netdata_health_engine::message::{Command, edit_line, fitted};
use std::time::Instant;
use uuid::Uuid;

/// How long a test waits for a script.
#[cfg(feature = "agent-tests")]
const TEST_WAIT_MS: i32 = 60_000;

pub(crate) struct Raised {
    pub(crate) alert: u32,
    pub(crate) name: String,
    pub(crate) node: String,
    pub(crate) level: Level,
    pub(crate) since_ms: i64,
}

/// Sends messages.
pub(crate) struct Script {
    /// All raised alerts, which each message lists.
    pub(crate) raised: Vec<Raised>,
    pub(crate) default_recipient: String,
}

/// A script that was started. It is stopped when the letter is dropped.
struct Running {
    script: scripts::Script,
    /// When it is stopped, if there is a limit.
    end: Option<Instant>,
    alert: String,
    has_result: bool,
}

/// A message on its way. Without a script it could not be made, and never will be: it counts as one whose script failed.
pub(crate) struct Letter(Option<Running>);

impl Drop for Letter {
    fn drop(&mut self) {
        if let Some(running) = self.0.as_ref().filter(|running| !running.has_result) {
            log_stopped(&running.alert, "the Agent ends");
        }
    }
}

fn log_error(text: &str) {
    // SAFETY: the text is valid for the call.
    unsafe { c::nd_alerts_log_error(c::Bytes::of(text)) };
}

fn log_stopped(alert: &str, why: &str) {
    log_error(&format!(
        "the notification script of the alert '{alert}' is stopped, because {why}"
    ));
}

fn status(level: Level) -> &'static [u8] {
    match level {
        Level::Clear => b"CLEAR",
        Level::Warning => b"WARNING",
        Level::Critical => b"CRITICAL",
    }
}

/// The script knows no infinity.
fn number(value: f64) -> f64 {
    if value.is_finite() { value } else { f64::NAN }
}

pub(crate) fn words(value: f64, unit: &[u8]) -> Vec<u8> {
    match value {
        f64::INFINITY => b"infinite".to_vec(),
        f64::NEG_INFINITY => b"-infinite".to_vec(),
        value => value_text(value, unit),
    }
}

/// 0 for less than nothing, and the most that fits.
fn seconds(ms: i64) -> u32 {
    u32::try_from((ms / 1000).max(0)).unwrap_or(u32::MAX)
}

impl Post for Script {
    type Letter = Letter;

    fn is_silenced(&self, transition: &Transition) -> bool {
        let place = &transition.place;
        let name = text_of(&transition.message.labels, "alertname");
        let [node, name, chart, context] =
            [&*place.node, name, &place.chart, &place.context].map(c::Bytes::of);
        // SAFETY: all texts live until the call returns.
        unsafe { c::nd_alerts_is_silenced(node, name, chart, context) }
    }

    fn send(
        &self,
        transition: &Transition,
        before: &Told,
        to: &[Option<String>],
    ) -> Option<Letter> {
        let Transition {
            place,
            origin,
            message,
            ..
        } = transition;
        let sender = Sender::of_node(&Uuid::parse_str(&place.node).unwrap_or_default())?;
        let fit = |text: &str| fitted(text.as_bytes());

        let others = |level: Level| {
            let others = self.raised.iter().filter(move |one| {
                one.level == level && one.node == place.node && one.alert != message.alert
            });
            let texts = others.map(|one| format!("{}={}", one.name, one.since_ms / 1000));
            texts.collect::<Vec<_>>()
        };
        let (warnings, criticals) = (others(Level::Warning), others(Level::Critical));

        let labels = message.labels.iter().filter(|label| label.0 != "alertname");
        let labels: Vec<_> = labels
            .map(|(name, value)| format!("{name} = {value}"))
            .collect();
        let to = to
            .iter()
            .map(|one| &**one.as_ref().unwrap_or(&self.default_recipient));
        let to = to.collect::<Vec<_>>().join(" ");

        let name = text_of(&message.labels, "alertname");
        let summary = text_of(&message.annotations, "summary");
        let summary = match sender.is_summary_used && !summary.is_empty() {
            true => summary,
            false => name,
        };
        // the script would say that it recovered
        let info = match message.to {
            Level::Clear => transition.info(),
            _ => text_of(&message.annotations, "description").to_owned(),
        };
        let chart = match place.chart.is_empty() {
            true => &place.chart_name,
            false => &place.chart,
        };
        let class = match text_of(&message.labels, "class") {
            "" => "Unknown",
            class => class,
        };
        let edit = match origin.name.is_empty() || origin.name == DASHBOARD {
            true => Vec::new(),
            false => edit_line(
                format!("alerts.d/{}", origin.name).as_bytes(),
                origin.line.to_string().as_bytes(),
                &sender.user_directory,
                &sender.own_registry_hostname,
            ),
        };

        // a missing value is why it was raised, so the last one would mislead
        let value = match message.reason {
            Reason::NoData => None,
            _ => message.value.filter(|value| !value.is_nan()),
        };
        let old_value = before.value.unwrap_or(f64::NAN);
        let unit = fit(&message.unit);
        let mut uuid = Uuid::encode_buffer();
        let uuid = transition.uuid.hyphenated().encode_lower(&mut uuid);
        let fitted_name = fit(name);

        let command = Command {
            script: sender.script,
            recipient: &fit(&to),
            registry_hostname: &sender.registry_hostname,
            // one incident for the receivers that group by it
            entry: message.alert,
            alert: message.alert,
            event: transition.number,
            when: (message.time_ms / 1000) as u32,
            name: &fitted_name,
            chart: &fit(chart),
            status: status(message.to),
            old_status: status(before.level),
            value: number(value.unwrap_or(f64::NAN)),
            old_value: number(old_value),
            source: &fit(&origin.source()),
            duration: seconds(transition.duration_ms),
            raised_for: seconds(transition.raised_for_ms),
            units: &unit,
            info: &fit(&info),
            value_text: &value.map_or_else(|| b"no data".to_vec(), |value| words(value, &unit)),
            old_value_text: &words(old_value, &unit),
            expression: &fit(&origin.expr),
            details: &fit(&labels.join(", ")),
            warning_count: warnings.len() as u32,
            critical_count: criticals.len() as u32,
            warnings: &fit(&warnings.join(",")),
            criticals: &fit(&criticals.join(",")),
            class: &fit(class),
            edit: &edit,
            machine_guid: &sender.machine_guid,
            transition: uuid.as_bytes(),
            summary: &fit(summary),
            context: &fit(&place.context),
            component: &fit(text_of(&message.labels, "component")),
            kind: &fit(text_of(&message.labels, "type")),
        };
        let alert = String::from_utf8_lossy(&fitted_name).into_owned();
        let Some(line) = command.line() else {
            log_error(&format!("cannot make the message of the alert '{alert}'"));
            return Some(Letter(None));
        };
        #[cfg(feature = "agent-tests")]
        // SAFETY: the text is valid for the call.
        unsafe {
            c::nd_alerts_trace_message(c::Bytes::of_bytes(&line));
        }
        let Some(script) = scripts::Script::start(line) else {
            log_error(&format!(
                "cannot start the notification script, and tries again later, for the alert '{alert}'"
            ));
            return None;
        };
        Some(Letter(Some(Running {
            script,
            end: time_limit().map(|limit| Instant::now() + limit),
            alert,
            has_result: false,
        })))
    }

    fn result(letter: &mut Letter) -> Option<i32> {
        let Some(running) = &mut letter.0 else {
            return Some(STOPPED);
        };
        #[cfg(not(feature = "agent-tests"))]
        let wait_ms = 0;
        #[cfg(feature = "agent-tests")]
        // SAFETY: it has no conditions.
        let wait_ms = match unsafe { c::nd_alerts_has_test_clock() } {
            true => TEST_WAIT_MS,
            false => 0,
        };
        let code = match running.script.wait(wait_ms) {
            // a script that a signal ended has a negative code
            Progress::Ended(code) if code < 0 => STOPPED,
            Progress::Ended(code) => code,
            Progress::Running if running.end.is_none_or(|end| Instant::now() < end) => return None,
            Progress::Running | Progress::Lost => {
                log_stopped(&running.alert, "it takes too long");
                STOPPED
            }
        };
        running.has_result = true;
        Some(code)
    }

    fn end(mut letters: Vec<Letter>) {
        letters.retain(|letter| {
            let running = letter.0.as_ref();
            running.is_some_and(|running| running.script.is_running())
        });
        scripts::stop_together(letters);
    }
}
