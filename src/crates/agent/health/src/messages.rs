// SPDX-License-Identifier: GPL-3.0-or-later
//! Sends the messages of the alerts, and looks after their scripts. Only the health thread does.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use netdata_health_engine::engine::{Message, Status};
use netdata_health_engine::log::{Entry, State, flags};
use netdata_health_engine::message::{Command, edit_command};
use uuid::Uuid;

use crate::Health;
use crate::clock::EngineTime;
use crate::health::lock;
use crate::host::Pinned;
use crate::log::NodeLog;
use crate::node::in_words;
use crate::scripts::{STOPPED, Script};
use crate::sql::Id;

/// The most and the fewest scripts that run at once, whatever memory there is. The other messages wait.
pub(crate) const MOST_AT_ONCE: usize = 1024;
const FEWEST_AT_ONCE: usize = 64;

/// How many scripts run at once. Measured, one that waits has 5.6 MiB of its own, without the program that sends: a shell that
/// has read `alarm-notify.sh`, and a child. If all hang they take about a quarter of the memory.
pub(crate) fn scripts_at_once(memory: Option<u64>) -> usize {
    const OF_ONE: u64 = 8 << 20;
    let fitting = memory.map_or(0, |bytes| bytes / 4 / OF_ONE);
    usize::try_from(fitting)
        .unwrap_or(MOST_AT_ONCE)
        .clamp(FEWEST_AT_ONCE, MOST_AT_ONCE)
}

/// Of these places only alerts with a critical message take the last ones: others that hang do not hold it up.
pub(crate) const fn for_critical(at_once: usize) -> usize {
    at_once / 4
}

pub(crate) const LOOK_EVERY: Duration = Duration::from_secs(1);

/// While messages wait.
const LOOK_EVERY_IF_FULL: Duration = Duration::from_millis(100);

/// How long the end of the daemon waits for scripts.
const LAST_MESSAGES: Duration = Duration::from_secs(1);

const SECOND_US: u64 = 1_000_000;

/// After a script that did not start, or a question that the database did not answer.
const RETRY_US: u64 = SECOND_US;

/// So often a script is tried, until its message is given up.
const MOST_TRIES: u32 = 60;

/// A message that waits for so long is in the log of the daemon, and again after the same time.
const LONG_US: u64 = 60 * SECOND_US;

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

/// Who gets a free place first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Urgency {
    Critical,
    Warning,
    Clear,
    /// Of an alert that stays raised.
    Repetition,
}

struct Waiting {
    letter: Letter,
    /// For the shell.
    line: Vec<u8>,
    since: u64,
    tries: u32,
    /// A CLEAR of which the database did not say whether people were told of what it ends.
    is_unsure: bool,
}

/// A place in the line: those of the same urgency are in the order in which they came.
type Turn = (Urgency, u64);

/// The node and the number of an alert.
type Who = (Id, u32);

/// The messages of one alert go one after the other, so that people get them in their order.
#[derive(Default)]
struct OfAlert {
    is_running: bool,
    waiting: VecDeque<Waiting>,
    /// `None` while one runs, or while it waits for the database.
    turn: Option<Turn>,
}

#[derive(Default)]
struct Queue {
    running: Vec<Running>,
    of_alerts: HashMap<Who, OfAlert>,
    turns: BTreeMap<Turn, Who>,
    last_turn: u64,
    /// How many wait, of all alerts.
    count: usize,
    /// Alerts whose next message waits for the database.
    unanswered: Vec<Who>,
    looked: Option<u64>,
    /// Before these times nothing is started, and the database is not asked.
    start_again: u64,
    ask_again: u64,
    /// When it was last seen how long they wait.
    timed: u64,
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
        is_unsure: bool,
    ) -> Sent {
        let log = &node.of.log;
        let event = &entry.event;
        if event.last_repeat != 0 && lock(&self.messages.0).has(&who(log, event.alert)) {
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
            warnings: &in_time_of_day(&message.warnings.list, &self.engine_time),
            criticals: &in_time_of_day(&message.criticals.list, &self.engine_time),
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
        let waiting = Waiting {
            letter,
            line,
            since: self.clock.monotonic_us(),
            tries: 0,
            is_unsure,
        };
        queue.put(self, waiting);
        queue.start(self);
        Sent::Yes
    }

    /// The status in the last message of the alert that waits for its script, if there is one. People will get it.
    pub(crate) fn last_waiting(&self, log: &NodeLog, alert: u32) -> Option<Status> {
        let queue = lock(&self.messages.0);
        let of = queue.of_alerts.get(&who(log, alert))?;
        let last = of.waiting.iter().rfind(|waiting| !waiting.gives_way())?;
        Some(last.letter.entry.event.status)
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

    /// The daemon ends: gives the scripts a last moment, and stops the others. The messages that wait are not marked as sent, so
    /// the next start decides them again, by what is true then.
    pub(crate) fn stop_messages(&self) {
        let mut queue = lock(&self.messages.0);
        if queue.count != 0 {
            tracing::warn!(
                "HEALTH: the Agent ends while {} alert notifications wait for their script. The next start sends what is still true then.",
                queue.count
            );
        }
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
        while !queue.running.is_empty() || queue.count != 0 {
            queue.look(self, self.clock.monotonic_us());
            queue.start(self);
        }
    }
}

fn who(log: &NodeLog, alert: u32) -> Who {
    (log.node, alert)
}

impl Letter {
    fn who(&self) -> Who {
        who(&self.log, self.entry.event.alert)
    }

    fn save(&self, health: &Health) {
        health.with_pinned(&self.log.node, |node| {
            if node.is_some() {
                self.log.save(health, node, &self.entry);
            }
        });
    }

    /// Nobody is told of it.
    fn give_up(self, health: &Health, flags: u32) {
        self.entry.set(flags | flags::PROCESSED);
        self.save(health);
    }
}

impl Waiting {
    fn urgency(&self) -> Urgency {
        let event = &self.letter.entry.event;
        match event.status {
            _ if event.last_repeat != 0 => Urgency::Repetition,
            Status::Critical => Urgency::Critical,
            Status::Warning => Urgency::Warning,
            _ => Urgency::Clear,
        }
    }

    /// A newer message of the alert makes it needless.
    fn gives_way(&self) -> bool {
        self.is_unsure || self.letter.entry.event.last_repeat != 0
    }

    /// The entry counts as sent from the start of its script on, not before. Gives the message back if it did not start.
    fn start(self, health: &Health) -> Result<Running, Self> {
        let at = health.clock();
        let Some(script) = health.scripts.start(&self.line) else {
            return Err(self);
        };
        let letter = self.letter;
        letter.entry.change(|state| {
            state.sent_at = at;
            state.flags |= flags::PROCESSED | flags::EXEC_RUN | flags::EXEC_IN_PROGRESS;
        });
        letter.log.note_sent(&letter.entry.event);
        letter.save(health);
        Ok(Running {
            letter,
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

/// The other raised alerts as `name=time,...`, with the times of the engine. A name has no `=` or `,`.
pub(crate) fn in_time_of_day<'a>(list: &'a [u8], time: &EngineTime) -> Cow<'a, [u8]> {
    if time.ahead() == 0 {
        return list.into();
    }
    let changed = String::from_utf8_lossy(list)
        .split(',')
        .map(|one| match one.rsplit_once('=') {
            Some((name, at)) => {
                let at = at.parse().unwrap_or_default();
                format!("{name}={}", time.time_of_day(at))
            }
            None => one.to_owned(),
        })
        .collect::<Vec<_>>();
    changed.join(",").into_bytes().into()
}

impl Queue {
    /// Whether an earlier message of the alert is still under way.
    fn has(&self, who: &Who) -> bool {
        self.of_alerts.contains_key(who)
    }

    fn put(&mut self, health: &Health, new: Waiting) {
        let who = new.letter.who();
        let of = self.of_alerts.entry(who).or_default();
        let (needless, kept) = std::mem::take(&mut of.waiting)
            .into_iter()
            .partition::<VecDeque<_>, _>(Waiting::gives_way);
        of.waiting = kept;
        of.waiting.push_back(new);
        self.count += 1;
        self.count -= needless.len();
        for waiting in needless {
            waiting.letter.give_up(health, 0);
        }
        self.unanswered.retain(|other| *other != who);
        self.line_up(who);
    }

    /// Gives an alert its turn, or a better one. That is of its most urgent message, also if another one goes before it.
    fn line_up(&mut self, who: Who) {
        let Some(of) = self.of_alerts.get_mut(&who) else {
            return;
        };
        if of.is_running {
            return;
        }
        let Some(urgency) = of.waiting.iter().map(Waiting::urgency).min() else {
            self.of_alerts.remove(&who);
            return;
        };
        let turn = match of.turn.take() {
            Some(old) => {
                self.turns.remove(&old);
                (urgency, old.1)
            }
            None => {
                self.last_turn += 1;
                (urgency, self.last_turn)
            }
        };
        of.turn = Some(turn);
        self.turns.insert(turn, who);
    }

    /// The first message in the line, if there is a place for it.
    fn take_next(&mut self, at_once: usize) -> Option<Waiting> {
        while let Some(first) = self.turns.first_entry() {
            let is_critical = first.key().0 == Urgency::Critical;
            let places = if is_critical {
                at_once
            } else {
                at_once - for_critical(at_once)
            };
            if self.running.len() >= places {
                return None;
            }
            let who = first.remove();
            let of = self.of_alerts.get_mut(&who)?;
            of.turn = None;
            if let Some(waiting) = of.waiting.pop_front() {
                self.count -= 1;
                return Some(waiting);
            }
            self.of_alerts.remove(&who);
        }
        None
    }

    fn put_back(&mut self, waiting: Waiting) {
        let of = self.of_alerts.entry(waiting.letter.who()).or_default();
        of.waiting.push_front(waiting);
        self.count += 1;
    }

    /// Starts what may start.
    fn start(&mut self, health: &Health) {
        let now = health.clock.monotonic_us();
        if now < self.start_again {
            return;
        }
        while let Some(mut waiting) = self.take_next(health.settings.scripts_at_once) {
            let who = waiting.letter.who();
            if waiting.is_unsure {
                let answer = if now < self.ask_again {
                    None
                } else {
                    let Letter { log, entry } = &waiting.letter;
                    log.last_sent(health, entry).ok()
                };
                match answer {
                    None => {
                        self.ask_again = self.ask_again.max(now + RETRY_US);
                        self.unanswered.push(who);
                        self.put_back(waiting);
                        continue;
                    }
                    Some(None | Some(Status::Clear)) => {
                        waiting.letter.give_up(health, 0);
                        self.line_up(who);
                        continue;
                    }
                    Some(Some(_)) => waiting.is_unsure = false,
                }
            }
            match waiting.start(health) {
                Ok(running) => {
                    self.running.push(running);
                    if let Some(of) = self.of_alerts.get_mut(&who) {
                        of.is_running = true;
                    }
                }
                Err(mut waiting) => {
                    waiting.tries += 1;
                    if waiting.tries < MOST_TRIES {
                        self.put_back(waiting);
                    } else {
                        tracing::error!(
                            "HEALTH: alert notification '{}' is given up, since its script does not start",
                            String::from_utf8_lossy(&waiting.letter.entry.event.name),
                        );
                        waiting.letter.give_up(health, flags::EXEC_FAILED);
                    }
                    // behind the others of its urgency: its own line can be what does not start
                    self.line_up(who);
                    self.start_again = now + RETRY_US;
                    return;
                }
            }
        }
    }

    /// Takes out the scripts that ended.
    fn look(&mut self, health: &Health, now: u64) {
        let limit = health.settings.time_limit();
        let mut at = 0;
        while let Some(running) = self.running.get_mut(at) {
            match running.look(now, limit) {
                Some(code) => {
                    let running = self.running.remove(at);
                    let who = running.letter.who();
                    running.end(health, code);
                    if let Some(of) = self.of_alerts.get_mut(&who) {
                        of.is_running = false;
                    }
                    self.line_up(who);
                }
                None => at += 1,
            }
        }
        if now >= self.ask_again {
            for who in std::mem::take(&mut self.unanswered) {
                self.line_up(who);
            }
        }
        self.log_long_waits(now);
        self.looked = Some(now);
    }

    fn log_long_waits(&mut self, now: u64) {
        if self.count == 0 || now.saturating_sub(self.timed) < LONG_US {
            return;
        }
        self.timed = now;
        let all = self.of_alerts.values().flat_map(|of| &of.waiting);
        let longest = all.map(|waiting| now.saturating_sub(waiting.since)).max();
        if let Some(longest) = longest.filter(|longest| *longest >= LONG_US) {
            tracing::warn!(
                "HEALTH: {} alert notifications wait for their script, the first one for {} seconds; {} scripts run",
                self.count,
                longest / SECOND_US,
                self.running.len(),
            );
        }
    }

    /// The time between two looks.
    fn pause(&self) -> Duration {
        if self.count == 0 {
            LOOK_EVERY
        } else {
            LOOK_EVERY_IF_FULL
        }
    }
}
