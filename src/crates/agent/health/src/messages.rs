// SPDX-License-Identifier: GPL-3.0-or-later
//! Sends the messages of the alerts, and looks after their scripts. Only the health thread does.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use netdata_health_engine::engine::Message;
use netdata_health_engine::log::{Entry, State, flags};
use netdata_health_engine::message::{Command, edit_command};
use uuid::Uuid;

use crate::Health;
use crate::health::lock;
use crate::host::Pinned;
use crate::log::NodeLog;
use crate::node::in_words;
use crate::scripts::{STOPPED, Script};

/// So many scripts run at once. More messages wait, the first one first.
const AT_ONCE: usize = 64;

pub(crate) const LOOK_EVERY: Duration = Duration::from_secs(1);

/// While messages wait.
const LOOK_EVERY_IF_FULL: Duration = Duration::from_millis(100);

/// How long the end of the daemon waits for scripts.
const LAST_MESSAGES: Duration = Duration::from_secs(1);

/// What people are told of, and the log that it is from.
struct Letter {
    log: Arc<NodeLog>,
    entry: Arc<Entry>,
}

struct Running {
    letter: Letter,
    script: Box<dyn Script>,
    /// By the clock that never goes back.
    since: u64,
}

#[derive(Default)]
struct Queue {
    running: Vec<Running>,
    /// Each with its line for the shell.
    waiting: VecDeque<(Letter, Vec<u8>)>,
    looked: Option<u64>,
}

#[derive(Default)]
pub(crate) struct Messages(Mutex<Queue>);

/// What became of a message.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Sent {
    /// Nothing is started, since a text is too long for an argument of the script.
    Impossible,
    /// The last message of the alert is still under way, so nobody has to be reminded of it.
    Needless,
    /// It is started now, or when it is its turn.
    Yes,
}

pub(crate) fn or<'a>(text: &'a [u8], other: &'a [u8]) -> &'a [u8] {
    if text.is_empty() { other } else { text }
}

impl Health {
    /// The host that a user edits the alerts of is the daemon itself.
    pub(crate) fn own_registry_name(&self) -> Vec<u8> {
        let own = self.hosts().and_then(|hosts| hosts.localhost());
        own.map_or_else(Vec::new, |own| {
            own.info().registry_hostname.as_bytes().to_vec()
        })
    }

    /// Has people told of an entry.
    pub(crate) fn send_letter(
        &self,
        node: Pinned<'_>,
        entry: &Arc<Entry>,
        state: &State,
        message: &Message<'_>,
    ) -> Sent {
        let log = &node.of.log;
        let event = &entry.event;
        if event.last_repeat != 0 && lock(&self.messages.0).has(log, entry) {
            return Sent::Needless;
        }
        let Some(texts) = &state.texts else {
            return Sent::Impossible;
        };
        let settings = &self.settings;
        let info = node.host.info().clone();
        let definition = &texts.rule.definition;
        let place: &[u8] = &texts.rule.place;
        let edit = if place.is_empty() {
            b"UNKNOWN=0=UNKNOWN".to_vec()
        } else {
            edit_command(place, &settings.user_directory, &self.own_registry_name())
        };
        let summary = if settings.is_summary_used {
            or(&texts.summary, &event.name)
        } else {
            &event.name
        };
        let transition = Uuid::from_bytes(event.transition).to_string();
        let command = Command {
            script: &definition.exec,
            recipient: &definition.recipient,
            registry_hostname: info.registry_hostname.as_bytes(),
            entry: event.number,
            alert: event.alert,
            event: event.event,
            when: event.when as u32,
            name: &event.name,
            chart: or(&event.chart, b"NOCHART"),
            status: event.status.name().as_bytes(),
            old_status: event.old_status.name().as_bytes(),
            value: event.value,
            old_value: event.old_value,
            source: or(place, b"UNKNOWN"),
            duration: u32::try_from(event.duration.max(0)).unwrap_or(u32::MAX),
            raised_for: message.raised_for,
            units: &texts.units,
            info: &texts.info,
            value_text: &in_words(event.value, &texts.units),
            old_value_text: &in_words(event.old_value, &texts.units),
            expression: message.expression,
            details: message.log,
            warning_count: message.warnings.count as u32,
            critical_count: message.criticals.count as u32,
            warnings: &message.warnings.list,
            criticals: &message.criticals.list,
            class: or(&definition.class, b"Unknown"),
            edit: &edit,
            machine_guid: node.host.machine_guid_text.as_bytes(),
            transition: transition.as_bytes(),
            summary,
            context: &texts.context,
            component: &definition.component,
            kind: &definition.kind,
        };
        let Some(mut line) = command.line() else {
            tracing::error!("Failed to format command arguments");
            return Sent::Impossible;
        };
        // Thousands can wait after a start, and the space of a text that grew is up to twice its length.
        line.shrink_to_fit();
        let letter = Letter {
            log: log.clone(),
            entry: entry.clone(),
        };
        let mut queue = lock(&self.messages.0);
        queue.waiting.push_back((letter, line));
        queue.start(self);
        Sent::Yes
    }

    /// Looks after the scripts, if it is time to. Returns when to come again.
    pub(crate) fn tend(&self) -> Duration {
        let mut queue = lock(&self.messages.0);
        let now = self.clock.monotonic_us();
        let pause = queue.pause().as_micros() as u64;
        if queue
            .looked
            .is_none_or(|looked| now.saturating_sub(looked) >= pause)
        {
            queue.look(self, now);
            queue.start(self);
        }
        queue.pause()
    }

    /// The daemon ends: gives the scripts a last moment, and stops the others.
    pub(crate) fn stop_messages(&self) {
        let mut queue = lock(&self.messages.0);
        // of this computer, not of a test: nobody would move another clock
        let start = Instant::now();
        while !queue.running.is_empty() && start.elapsed() < LAST_MESSAGES {
            queue.look(self, self.clock.monotonic_us());
            std::thread::sleep(Duration::from_millis(20));
        }
        for running in std::mem::take(&mut queue.running) {
            running.log_stop("is still running while the Agent ends");
            running.end(self, STOPPED);
        }
    }
}

#[cfg(test)]
impl Health {
    /// Until none runs or waits.
    pub(crate) fn finish_messages(&self) {
        let mut queue = lock(&self.messages.0);
        while !queue.running.is_empty() || !queue.waiting.is_empty() {
            queue.look(self, self.clock.monotonic_us());
            queue.start(self);
        }
    }
}

impl Letter {
    fn is_of(&self, log: &NodeLog, entry: &Entry) -> bool {
        self.log.node == log.node && self.entry.event.alert == entry.event.alert
    }

    fn save(&self, health: &Health) {
        health.with_pinned(&self.log.node, |node| {
            if node.is_some() {
                self.log.save(health, node, &self.entry);
            }
        });
    }

    fn start(self, health: &Health, line: Vec<u8>) -> Option<Running> {
        let at = health.clock();
        let script = health.scripts.start(line);
        if script.is_none() {
            tracing::error!("Failed to execute alarm notification");
        }
        self.entry.change(|state| {
            state.sent_at = at;
            state.flags |= flags::PROCESSED | flags::EXEC_RUN;
            if script.is_some() {
                state.flags |= flags::EXEC_IN_PROGRESS;
            }
        });
        self.save(health);
        script.map(|script| Running {
            letter: self,
            script,
            since: health.clock.monotonic_us(),
        })
    }
}

impl Running {
    /// The exit code, once the script ended, or takes too long.
    fn look(&mut self, now: u64, limit: Option<Duration>) -> Option<i32> {
        if let Some(code) = self.script.result() {
            return Some(code);
        }
        let limit = limit?;
        if u128::from(now.saturating_sub(self.since)) < limit.as_micros() {
            return None;
        }
        self.log_stop("is still running past its execution timeout");
        Some(STOPPED)
    }

    fn log_stop(&self, why: &str) {
        tracing::error!(
            "HEALTH: alert notification '{}' (pid {}) {why} - killing it",
            String::from_utf8_lossy(&self.letter.entry.event.name),
            self.script.id().unwrap_or_default(),
        );
    }

    /// Takes note of the end. A script that still runs is stopped.
    fn end(self, health: &Health, code: i32) {
        self.letter.entry.change(|state| {
            state.exit_code = code;
            state.flags &= !flags::EXEC_IN_PROGRESS;
            if code != 0 {
                state.flags |= flags::EXEC_FAILED;
            }
        });
        self.letter.save(health);
    }
}

impl Queue {
    /// Whether an earlier message of the same alert is still under way.
    fn has(&self, log: &NodeLog, entry: &Entry) -> bool {
        let running = self.running.iter().map(|running| &running.letter);
        let waiting = self.waiting.iter().map(|(letter, _)| letter);
        running
            .chain(waiting)
            .any(|letter| letter.is_of(log, entry))
    }

    /// Starts what may start. The messages of one alert go one after the other, so that people get them in their order.
    fn start(&mut self, health: &Health) {
        let mut at = 0;
        while self.running.len() < AT_ONCE
            && let Some((letter, _)) = self.waiting.get(at)
        {
            let is_same = |other: &Letter| other.is_of(&letter.log, &letter.entry);
            let mut before = self.waiting.iter().take(at);
            if self.running.iter().any(|running| is_same(&running.letter))
                || before.any(|(other, _)| is_same(other))
            {
                at += 1;
                continue;
            }
            if let Some((letter, line)) = self.waiting.remove(at) {
                self.running.extend(letter.start(health, line));
            }
        }
    }

    /// Takes out the scripts that ended.
    fn look(&mut self, health: &Health, now: u64) {
        let limit = health.settings.time_limit();
        let mut at = 0;
        while let Some(running) = self.running.get_mut(at) {
            match running.look(now, limit) {
                Some(code) => self.running.remove(at).end(health, code),
                None => at += 1,
            }
        }
        self.looked = Some(now);
    }

    /// The time between two looks.
    fn pause(&self) -> Duration {
        if self.waiting.is_empty() {
            LOOK_EVERY
        } else {
            LOOK_EVERY_IF_FULL
        }
    }
}
