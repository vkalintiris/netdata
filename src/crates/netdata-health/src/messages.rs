// SPDX-License-Identifier: GPL-3.0-or-later
//! Sends the messages of the alerts of `health.d`, and looks after their scripts. Only the health thread does.

use std::collections::VecDeque;
use std::ffi::{CString, c_char, c_int, c_void};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use netdata_health_engine::engine::Message;
use netdata_health_engine::log::{Entry, State, flags};
use netdata_health_engine::message::{Command, edit_command};
use uuid::Uuid;

use crate::entry::{self, lock};
use crate::interface as c;
use crate::log::NodeLog;
use crate::scripts::{self, Progress, STOPPED, Script};
use crate::settings;

/// So many scripts run at once. More messages wait, the first one first.
const AT_ONCE: usize = 64;

const LOOK_EVERY: Duration = Duration::from_secs(1);

/// While messages wait.
const LOOK_EVERY_IF_FULL: Duration = Duration::from_millis(100);

/// How long the end of the Agent waits for scripts.
const LAST_MESSAGES: Duration = Duration::from_secs(1);

static SCRIPTS: Mutex<Scripts> = Mutex::new(Scripts {
    running: Vec::new(),
    waiting: VecDeque::new(),
    looked: None,
});

/// What each message says of the Agent and of a node.
pub struct Sender {
    /// For the alerts that name none.
    pub script: &'static [u8],
    pub is_summary_used: bool,
    pub registry_hostname: Vec<u8>,
    pub machine_guid: Vec<u8>,
    /// Of the Agent itself: there a user edits an alert.
    pub own_registry_hostname: Vec<u8>,
    pub user_directory: Vec<u8>,
}

unsafe extern "C" fn take_sender(context: *mut c_void, sender: *const c::Sender) {
    // SAFETY: the context is the option of the caller below, and the texts are valid for the call.
    unsafe {
        let sender = &*sender;
        *context.cast::<Option<Sender>>() = Some(Sender {
            script: settings::script(),
            is_summary_used: settings::get().is_summary_used,
            registry_hostname: sender.registry_hostname.get().into(),
            machine_guid: sender.machine_guid.get().into(),
            own_registry_hostname: sender.own_registry_hostname.get().into(),
            user_directory: sender.user_directory.get().into(),
        });
    }
}

impl Sender {
    /// Without a host it is the Agent itself.
    ///
    /// # Safety
    /// The host is null or valid.
    unsafe fn of(host: *mut c::RRDHOST) -> Option<Self> {
        let mut sender = None;
        // SAFETY: the caller promises it for the host, and the visitor gets what it expects.
        unsafe { c::nd_health_sender(host, take_sender, (&raw mut sender).cast()) };
        sender
    }

    /// Of the node with this id, or of the Agent itself when the node is not known any more.
    pub fn of_node(id: &Uuid) -> Option<Self> {
        // SAFETY: the host is valid until it is unpinned.
        unsafe {
            let host = c::nd_health_pin(id.as_bytes());
            let sender = Self::of(host);
            if !host.is_null() {
                c::nd_health_unpin(host);
            }
            sender
        }
    }
}

/// How the badges write a value.
pub fn value_text(value: f64, units: &[u8]) -> Vec<u8> {
    unsafe extern "C" {
        fn format_value_and_unit(
            text: *mut c_char,
            size: usize,
            value: f64,
            units: *const c_char,
            precision: c_int,
        ) -> *mut c_char;
    }

    // the units have no NUL
    let units = CString::new(units).unwrap_or_default();
    let mut text = [0_u8; 101];
    // SAFETY: the function writes a text with its end into the space that it is told, and the units are valid for the call.
    unsafe {
        let space = text.as_mut_ptr().cast();
        format_value_and_unit(space, text.len() - 1, value, units.as_ptr(), -1);
    }
    let end = text.iter().position(|byte| *byte == 0);
    text[..end.unwrap_or(0)].into()
}

/// The time after which a script is stopped, if there is a limit.
pub fn time_limit() -> Option<Duration> {
    u64::try_from(settings::get().script_time_limit)
        .ok()
        .filter(|seconds| *seconds > 0)
        .map(Duration::from_secs)
}

/// What people are told of, and the log that it is from.
struct Letter {
    log: Arc<NodeLog>,
    entry: Arc<Entry>,
}

struct Running {
    letter: Letter,
    script: Script,
    since: Instant,
}

struct Scripts {
    running: Vec<Running>,
    /// Each with its line for the shell.
    waiting: VecDeque<(Letter, Vec<u8>)>,
    looked: Option<Instant>,
}

/// What became of a message.
#[derive(PartialEq, Eq)]
pub(crate) enum Sent {
    /// Nothing is started, since a text is too long for an argument of the script.
    Impossible,
    /// The last message of the alert is still under way, so nobody has to be reminded of it.
    Needless,
    /// It is started now, or when it is its turn.
    Yes,
}

fn or<'a>(text: &'a [u8], other: &'a [u8]) -> &'a [u8] {
    if text.is_empty() { other } else { text }
}

/// Has people told of an entry.
///
/// # Safety
/// The host is valid.
pub(crate) unsafe fn send(
    host: *mut c::RRDHOST,
    log: &Arc<NodeLog>,
    entry: &Arc<Entry>,
    state: &State,
    message: &Message<'_>,
) -> Sent {
    let event = &entry.event;
    if event.last_repeat != 0 && lock(&SCRIPTS).has(log, entry) {
        return Sent::Needless;
    }
    // SAFETY: the caller promises that the host is valid.
    let (Some(texts), Some(sender)) = (&state.texts, unsafe { Sender::of(host) }) else {
        return Sent::Impossible;
    };
    let definition = &texts.rule.definition;
    let place: &[u8] = &texts.rule.place;
    let edit = match place.is_empty() {
        true => b"UNKNOWN=0=UNKNOWN".to_vec(),
        false => edit_command(place, &sender.user_directory, &sender.own_registry_hostname),
    };
    let summary = match sender.is_summary_used {
        true => or(&texts.summary, &event.name),
        false => &event.name,
    };
    let mut transition = Uuid::encode_buffer();
    let transition = Uuid::from_bytes(event.transition)
        .hyphenated()
        .encode_lower(&mut transition);
    let command = Command {
        script: &definition.exec,
        recipient: &definition.recipient,
        registry_hostname: &sender.registry_hostname,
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
        value_text: &value_text(event.value, &texts.units),
        old_value_text: &value_text(event.old_value, &texts.units),
        expression: message.expression,
        details: message.log,
        warning_count: message.warnings.count as u32,
        critical_count: message.criticals.count as u32,
        warnings: &message.warnings.list,
        criticals: &message.criticals.list,
        class: or(&definition.class, b"Unknown"),
        edit: &edit,
        machine_guid: &sender.machine_guid,
        transition: transition.as_bytes(),
        summary,
        context: &texts.context,
        component: &definition.component,
        kind: &definition.kind,
    };
    let line = command.line();
    #[cfg(feature = "agent-tests")]
    trace(&command, line.is_some());
    let Some(mut line) = line else {
        entry::log(c::Severity::Error, &[b"Failed to format command arguments"]);
        return Sent::Impossible;
    };
    // Thousands can wait after a start, and the space of a text that grew is up to twice its length.
    line.shrink_to_fit();
    let letter = Letter {
        log: log.clone(),
        entry: entry.clone(),
    };
    let mut scripts = lock(&SCRIPTS);
    scripts.waiting.push_back((letter, line));
    scripts.start();
    Sent::Yes
}

#[cfg(feature = "agent-tests")]
fn trace(command: &Command<'_>, is_sent: bool) {
    let outcome = match is_sent {
        true => c"sent",
        false => c"an argument of the command is too long",
    };
    let message = c::Message {
        entry: command.entry,
        name: c::Bytes::of(command.name),
        script: c::Bytes::of(command.script),
        recipient: c::Bytes::of(command.recipient),
        summary: c::Bytes::of(command.summary),
        info: c::Bytes::of(command.info),
        expression: c::Bytes::of(command.expression),
        details: c::Bytes::of(command.details),
        raised_for: command.raised_for,
        warning_count: command.warning_count,
        critical_count: command.critical_count,
        warnings: c::Bytes::of(command.warnings),
        criticals: c::Bytes::of(command.criticals),
    };
    // SAFETY: the texts are valid for the calls.
    unsafe {
        c::nd_health_trace_notification(command.entry, outcome.as_ptr());
        c::nd_health_trace_message(&message);
    }
}

impl Letter {
    fn is_of(&self, log: &NodeLog, entry: &Entry) -> bool {
        self.log.node == log.node && self.entry.event.alert == entry.event.alert
    }

    fn save(&self) {
        // SAFETY: the host is valid until it is unpinned.
        unsafe {
            let host = c::nd_health_pin(&self.log.node);
            if !host.is_null() {
                self.log.save(host, &self.entry);
                c::nd_health_unpin(host);
            }
        }
    }

    fn start(self, line: Vec<u8>) -> Option<Running> {
        // SAFETY: it has no conditions.
        let at = unsafe { c::nd_health_clock() };
        let script = Script::start(line);
        if script.is_none() {
            entry::log(
                c::Severity::Error,
                &[b"Failed to execute alarm notification"],
            );
        }
        self.entry.change(|state| {
            state.sent_at = at;
            state.flags |= flags::PROCESSED | flags::EXEC_RUN;
            if script.is_some() {
                state.flags |= flags::EXEC_IN_PROGRESS;
            }
        });
        self.save();
        script.map(|script| Running {
            letter: self,
            script,
            since: Instant::now(),
        })
    }
}

impl Running {
    /// The exit code, once the script ended. One that takes too long is stopped.
    fn look(&mut self, at_most: i32, limit: Option<Duration>) -> Option<i32> {
        let why: &[u8] = match self.script.wait(at_most) {
            Progress::Ended(code) => return Some(code),
            Progress::Running if limit.is_none_or(|limit| self.since.elapsed() < limit) => {
                return None;
            }
            Progress::Running => b"is still running past its execution timeout",
            Progress::Lost => b"could not be waited for (status channel error)",
        };
        self.log_stop(why);
        Some(STOPPED)
    }

    fn log_stop(&mut self, why: &[u8]) {
        let pid = self.script.pid().to_string();
        let parts: [&[u8]; 7] = [
            b"HEALTH: alert notification '",
            &self.letter.entry.event.name,
            b"' (pid ",
            pid.as_bytes(),
            b") ",
            why,
            b" - killing it",
        ];
        entry::log(c::Severity::Error, &parts);
    }

    /// Takes note of the end. The script is given back, because it may have to be stopped.
    fn end(self, code: i32) -> Script {
        self.letter.entry.change(|state| {
            state.exit_code = code;
            state.flags &= !flags::EXEC_IN_PROGRESS;
            if code != 0 {
                state.flags |= flags::EXEC_FAILED;
            }
        });
        self.letter.save();
        self.script
    }
}

impl Scripts {
    /// Whether an earlier message of the same alert is still under way.
    fn has(&self, log: &NodeLog, entry: &Entry) -> bool {
        let mut letters = self.running.iter().map(|running| &running.letter);
        letters.any(|letter| letter.is_of(log, entry))
            || self
                .waiting
                .iter()
                .any(|(letter, _)| letter.is_of(log, entry))
    }

    /// Starts what may start. The messages of one alert go one after the other, so that people get them in their order.
    fn start(&mut self) {
        let mut at = 0;
        while self.running.len() < AT_ONCE && at < self.waiting.len() {
            let letter = &self.waiting[at].0;
            let is_same = |other: &Letter| other.is_of(&letter.log, &letter.entry);
            if self.running.iter().any(|running| is_same(&running.letter))
                || self
                    .waiting
                    .iter()
                    .take(at)
                    .any(|(other, _)| is_same(other))
            {
                at += 1;
                continue;
            }
            if let Some((letter, line)) = self.waiting.remove(at) {
                self.running.extend(letter.start(line));
            }
        }
    }

    /// Takes out the scripts that ended. Waits at most so many milliseconds for the first one.
    fn look(&mut self, mut at_most: i32) {
        let limit = time_limit();
        let (mut at, mut late) = (0, Vec::new());
        while let Some(running) = self.running.get_mut(at) {
            match running.look(std::mem::take(&mut at_most), limit) {
                Some(code) => {
                    let script = self.running.remove(at).end(code);
                    if script.is_running() {
                        late.push(script);
                    }
                }
                None => at += 1,
            }
        }
        scripts::stop_together(late);
        self.looked = Some(Instant::now());
    }

    /// The time between two looks.
    fn pause(&self) -> Duration {
        match self.waiting.is_empty() {
            true => LOOK_EVERY,
            false => LOOK_EVERY_IF_FULL,
        }
    }
}

/// Looks after the scripts, if it is time to. Returns when to come again.
pub(crate) fn tend() -> Duration {
    let mut scripts = lock(&SCRIPTS);
    if scripts
        .looked
        .is_none_or(|looked| looked.elapsed() >= scripts.pause())
    {
        scripts.look(0);
        scripts.start();
    }
    scripts.pause()
}

/// The Agent ends: gives the scripts a last moment, and stops the others.
pub(crate) fn stop() {
    let mut scripts = lock(&SCRIPTS);
    let start = Instant::now();
    while !scripts.running.is_empty() && start.elapsed() < LAST_MESSAGES {
        scripts.look(20);
    }
    let running = std::mem::take(&mut scripts.running);
    let stopped = running.into_iter().map(|mut running| {
        running.log_stop(b"is still running while the Agent ends");
        running.end(STOPPED)
    });
    scripts::stop_together(stopped.collect());
}

/// Waits until all messages are sent, or the Agent ends. For tests, where each run has to be the same.
#[cfg(feature = "agent-tests")]
pub(crate) fn wait_for_all() {
    let mut scripts = lock(&SCRIPTS);
    while entry::is_running() && !(scripts.running.is_empty() && scripts.waiting.is_empty()) {
        scripts.look(LOOK_EVERY.as_millis() as i32);
        scripts.start();
    }
}
