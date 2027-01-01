// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-alerts/src/post.rs at 5e09cda807. Changed: the daemon says who sends, and the scripts are
// [`Script`](crate::Script)s.
//! Sends the messages with `alarm-notify.sh`, or with the script of the user.
use crate::{
    Sender,
    definition::text_of,
    files::DASHBOARD,
    mail::{Post, Told},
    script::{self, STOPPED, Scripts},
    transition::Transition,
};
use netdata_alert_rules::{engine::Reason, settings::Level};
use netdata_health_engine::message::{ARGUMENT_SIZE, Command, edit_line, fitted};
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};
use uuid::Uuid;

/// The raised alerts of one level on one node, as a message lists them.
#[derive(Default)]
struct Group {
    all: HashSet<u32>,
    /// The first of them, so many that the text is full without any one of them.
    first: Vec<(u32, String)>,
    length: usize,
    longest: usize,
}

/// The raised alerts by node, warnings and critical ones.
#[derive(Default)]
pub(crate) struct Raised(HashMap<String, [Group; 2]>);

impl Raised {
    /// The newest first.
    pub(crate) fn add(&mut self, node: &str, level: Level, alert: u32, name: &str, since_ms: i64) {
        let [warnings, criticals] = self.0.entry(node.to_owned()).or_default();
        let group = match level {
            Level::Critical => criticals,
            _ => warnings,
        };
        group.all.insert(alert);
        if group.length.saturating_sub(group.longest) <= ARGUMENT_SIZE {
            let text = format!("{name}={}", since_ms / 1000);
            group.length += text.len() + 1;
            group.longest = group.longest.max(text.len() + 1);
            group.first.push((alert, text));
        }
    }

    /// How many others of this level the node has, and the text that lists the first of them.
    fn others(&self, node: &str, level: Level, own: u32) -> (u32, String) {
        let Some([warnings, criticals]) = self.0.get(node) else {
            return (0, String::new());
        };
        let group = match level {
            Level::Critical => criticals,
            _ => warnings,
        };
        let count = group.all.len() - usize::from(group.all.contains(&own));
        let texts = group.first.iter().filter(|one| one.0 != own);
        let texts: Vec<_> = texts.map(|one| one.1.as_str()).collect();
        (count as u32, texts.join(","))
    }
}

/// Who the messages need of the daemon.
pub(crate) trait Daemon {
    fn is_silenced(&self, node: &str, alert: &str, chart: &str, context: &str) -> bool;
    fn sender(&self, node: &str) -> Sender;
    fn scripts(&self) -> &dyn Scripts;
}

/// Sends messages.
pub(crate) struct Script<'a> {
    pub(crate) daemon: &'a dyn Daemon,
    /// All raised alerts, which each message lists.
    pub(crate) raised: &'a Raised,
    pub(crate) default_recipient: &'a str,
    pub(crate) is_summary_used: bool,
    pub(crate) time_limit: Option<Duration>,
}

/// A script that was started. It is stopped when the letter is dropped.
struct Running {
    script: Box<dyn script::Script>,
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

fn log_stopped(alert: &str, why: &str) {
    tracing::error!(
        source = "health",
        "ALERT RULES: the notification script of the alert '{alert}' is stopped, because {why}"
    );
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
        value => nd_text::units::format_value_and_unit(value, unit, None),
    }
}

/// 0 for less than nothing, and the most that fits.
fn seconds(ms: i64) -> u32 {
    u32::try_from((ms / 1000).max(0)).unwrap_or(u32::MAX)
}

impl Post for Script<'_> {
    type Letter = Letter;

    fn is_silenced(&self, transition: &Transition) -> bool {
        let place = &transition.place;
        let name = text_of(&transition.message.labels, "alertname");
        self.daemon
            .is_silenced(&place.node, name, &place.chart, &place.context)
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
        let sender = self.daemon.sender(&place.node);
        let fit = |text: &str| fitted(text.as_bytes());

        let others = |level| self.raised.others(&place.node, level, message.alert);
        let (warning_count, warnings) = others(Level::Warning);
        let (critical_count, criticals) = others(Level::Critical);

        let labels = message.labels.iter().filter(|label| label.0 != "alertname");
        let labels: Vec<_> = labels
            .map(|(name, value)| format!("{name} = {value}"))
            .collect();
        let to = to
            .iter()
            .map(|one| one.as_deref().unwrap_or(self.default_recipient));
        let to = to.collect::<Vec<_>>().join(" ");

        let name = text_of(&message.labels, "alertname");
        let summary = text_of(&message.annotations, "summary");
        let summary = match self.is_summary_used && !summary.is_empty() {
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
                sender.user_directory.as_bytes(),
                sender.own_registry_hostname.as_bytes(),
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
            script: &crate::system::script(sender.script.as_bytes()),
            recipient: &fit(&to),
            registry_hostname: sender.registry_hostname.as_bytes(),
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
            warning_count,
            critical_count,
            warnings: &fit(&warnings),
            criticals: &fit(&criticals),
            class: &fit(class),
            edit: &edit,
            machine_guid: sender.machine_guid.as_bytes(),
            transition: uuid.as_bytes(),
            summary: &fit(summary),
            context: &fit(&place.context),
            component: &fit(text_of(&message.labels, "component")),
            kind: &fit(text_of(&message.labels, "type")),
        };
        let alert = String::from_utf8_lossy(&fitted_name).into_owned();
        let Some(line) = command.line() else {
            tracing::error!(
                source = "health",
                "ALERT RULES: cannot make the message of the alert '{alert}'"
            );
            return Some(Letter(None));
        };
        let Some(script) = self.daemon.scripts().start(line) else {
            tracing::error!(
                source = "health",
                "ALERT RULES: cannot start the notification script, and tries again later, for the alert '{alert}'"
            );
            return None;
        };
        Some(Letter(Some(Running {
            script,
            end: self.time_limit.map(|limit| Instant::now() + limit),
            alert,
            has_result: false,
        })))
    }

    fn result(letter: &mut Letter) -> Option<i32> {
        let Some(running) = &mut letter.0 else {
            return Some(STOPPED);
        };
        let code = match running.script.result() {
            Some(code) => code,
            None if running.end.is_none_or(|end| Instant::now() < end) => return None,
            None => {
                log_stopped(&running.alert, "it takes too long");
                STOPPED
            }
        };
        running.has_result = true;
        Some(code)
    }

    /// Dropping a script stops it, and does not wait.
    fn end(letters: Vec<Letter>) {
        drop(letters);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_of_the_others_is_as_if_all_were_written() {
        let mut raised = Raised::default();
        let mut all = Vec::new();
        for number in 0..2000u32 {
            let name = format!(
                "a_rule_with_a_long_name_{}",
                "x".repeat(number as usize % 7)
            );
            raised.add("node", Level::Warning, number, &name, 5000);
            all.push((number, format!("{name}=5")));
        }
        raised.add("node", Level::Critical, 5000, "full", 9000);
        for own in [0, 7, 1999, 5000] {
            let (count, text) = raised.others("node", Level::Warning, own);
            let others = all.iter().filter(|one| one.0 != own);
            let others: Vec<_> = others.map(|one| one.1.as_str()).collect();
            assert_eq!(count as usize, others.len());
            let whole = others.join(",");
            assert!(text.len() < ARGUMENT_SIZE + 100);
            assert_eq!(fitted(text.as_bytes()), fitted(whole.as_bytes()));
        }
        assert_eq!(
            raised.others("node", Level::Critical, 5000),
            (0, String::new())
        );
        assert_eq!(
            raised.others("node", Level::Critical, 1),
            (1, "full=9".into())
        );
        assert_eq!(
            raised.others("elsewhere", Level::Critical, 1),
            (0, String::new())
        );
    }
}
