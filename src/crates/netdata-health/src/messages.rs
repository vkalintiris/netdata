// SPDX-License-Identifier: GPL-3.0-or-later
//! Sends the messages of the alerts of `health.d`, and waits for their scripts. Only the health thread does.

use std::ffi::{CString, c_char, c_int, c_void};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use netdata_health_engine::engine::Message;
use netdata_health_engine::log::{Entry, State, flags};
use netdata_health_engine::message::{Command, edit_command};
use uuid::Uuid;

use crate::entry::{self, is_running, lock};
use crate::interface as c;
use crate::scripts::{Progress, STOPPED, Script};

/// How often a wait looks whether the Agent ends.
const LOOK_EVERY_MS: i32 = 1000;

/// The scripts that were started and not waited for yet, the first one first.
static RUNNING: Mutex<Vec<Running>> = Mutex::new(Vec::new());

/// What each message says of the Agent and of a node.
pub struct Sender {
    pub script: Vec<u8>,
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
            script: sender.script.get().into(),
            is_summary_used: sender.is_summary_used,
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
    // SAFETY: it has no conditions.
    let seconds = unsafe { c::nd_health_time_limit() };
    u64::try_from(seconds)
        .ok()
        .filter(|seconds| *seconds > 0)
        .map(Duration::from_secs)
}

/// A script that tells people of an entry of the log.
pub(crate) struct Running {
    entry: Arc<Entry>,
    script: Script,
}

/// What became of a message.
pub(crate) enum Sent {
    /// Nothing was started, since a text is too long for an argument of the script.
    Impossible,
    /// When it was started. There is no script if that did not work.
    At(i64, Option<Running>),
}

fn or<'a>(text: &'a [u8], other: &'a [u8]) -> &'a [u8] {
    if text.is_empty() { other } else { text }
}

/// Starts the script for an entry.
///
/// # Safety
/// The host is valid.
pub(crate) unsafe fn send(
    host: *mut c::RRDHOST,
    entry: &Arc<Entry>,
    state: &State,
    message: &Message<'_>,
) -> Sent {
    let event = &entry.event;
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
    let Some(line) = line else {
        entry::log(c::Severity::Error, &[b"Failed to format command arguments"]);
        return Sent::Impossible;
    };
    // SAFETY: it has no conditions.
    let at = unsafe { c::nd_health_clock() };
    let script = Script::start(line);
    if script.is_none() {
        entry::log(
            c::Severity::Error,
            &[b"Failed to execute alarm notification"],
        );
    }
    let entry = entry.clone();
    Sent::At(at, script.map(|script| Running { entry, script }))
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

impl Running {
    /// Leaves it to `wait_for_all`.
    pub(crate) fn wait_later(self) {
        lock(&RUNNING).push(self);
    }

    /// A script that hangs must hold up neither the alerts of all nodes for longer than the limit, nor the end of the Agent. The
    /// time counts from here on.
    pub(crate) fn wait(mut self) {
        let start = Instant::now();
        let limit = time_limit();
        let code = loop {
            let why: &[u8] = match self.script.wait(LOOK_EVERY_MS) {
                Progress::Ended(code) => break code,
                Progress::Lost => b"could not be waited for (status channel error)",
                Progress::Running => {
                    let is_late = limit.is_some_and(|limit| start.elapsed() >= limit);
                    if is_running() && !is_late {
                        continue;
                    }
                    b"is still running past its execution timeout"
                }
            };
            let pid = self.script.pid().to_string();
            let parts: [&[u8]; 7] = [
                b"HEALTH: alert notification '",
                &self.entry.event.name,
                b"' (pid ",
                pid.as_bytes(),
                b") ",
                why,
                b" - killing it",
            ];
            entry::log(c::Severity::Error, &parts);
            break STOPPED;
        };
        drop(self.script);
        self.entry.change(|state| {
            state.exit_code = code;
            state.flags &= !flags::EXEC_IN_PROGRESS;
            if code != 0 {
                state.flags |= flags::EXEC_FAILED;
            }
        });
    }
}

/// Waits for the scripts that were started, until the Agent ends.
pub(crate) fn wait_for_all() {
    while is_running() {
        let next = {
            let mut running = lock(&RUNNING);
            match running.is_empty() {
                true => return,
                false => running.remove(0),
            }
        };
        next.wait();
    }
}
