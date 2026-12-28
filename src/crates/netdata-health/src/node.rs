// SPDX-License-Identifier: GPL-3.0-or-later
//! A host of the Agent as the engine sees it, and the place where its messages go.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr;
use std::sync::Arc;

use netdata_agent::{ChartRef, Labels, Scratch};
use netdata_health_engine::engine::{
    Alert, Answer, Chart, ChartId, Collection, Event, Flags, Made, Message, Node, Outbox, Reading,
    Reminder, Shared, Status, Unsent,
};
use netdata_health_engine::log::{self, Added, Entry, State, Texts, Who, flags};
use netdata_health_engine::pattern::Label;
#[cfg(feature = "agent-tests")]
use netdata_health_engine::{
    engine::{Part, Resolved},
    expression,
};

use uuid::Uuid;

use crate::entry::{self, Config, Pinned};
use crate::interface as c;
use crate::log::{Found, NodeLog};
use crate::messages::{self, Sent};
use crate::page::OK;
use crate::shown::{self, Alerts, Picture};
#[cfg(feature = "agent-tests")]
use crate::trace;
use crate::{round, told};

/// Copies a text to the `Vec<u8>` that `context` points to.
pub(crate) unsafe extern "C" fn copy_text(context: *mut c_void, text: c::Bytes) {
    // SAFETY: the caller of the function gave the vector and does not use it meanwhile; the text is valid for this call.
    unsafe { *context.cast::<Vec<u8>>() = text.get().to_vec() };
}

/// The texts of a chart as they are now.
pub(crate) fn texts_of(chart: ChartRef<'_>) -> Chart {
    let texts = chart.texts();
    Chart {
        id: texts.id.as_bytes().into(),
        name: texts.name.as_bytes().into(),
        context: texts.context.as_bytes().into(),
        family: texts.family.as_bytes().into(),
    }
}

fn labels_of(labels: &Labels) -> Vec<Label> {
    let copy = |label: &netdata_agent::Label| {
        let (name, value) = (label.name.as_bytes(), label.value.as_bytes());
        (name.to_vec(), value.to_vec())
    };
    labels.iter().map(copy).collect()
}

/// The engine knows a chart by its address.
pub(crate) fn chart_id(chart: ChartRef<'_>) -> ChartId {
    ChartId(chart.as_ptr().expose_provenance() as u64)
}

/// When an event of an alert happens.
#[derive(Clone, Copy)]
enum EventKind {
    /// An alert is made or removed, on any thread: the row is saved later, by another thread.
    Outside,
    /// The status changes in a pass: the row is saved after it.
    InPass,
    /// One more message for an alert that stays raised, in a pass. It is no entry of the log.
    Repetition,
}

/// A host during one call of C, or one turn.
///
/// Invariant: each chart that the engine names is valid: it only has charts that somebody kept when it got them, and C tells it,
/// under its lock, before a chart goes away.
pub(crate) struct Agent<'a> {
    node: Pinned<'a>,
    log: &'a Arc<NodeLog>,
    alerts: &'a Alerts,
    /// For the queries of a pass, `None` outside one.
    scratch: Option<&'a mut Scratch>,
    /// What the next alert is made from.
    next: Option<(Arc<Config>, Found)>,
    /// The last event, until its alert is published, which comes next. That of an alert that goes is not shown.
    recorded: Option<c::Recorded>,
    /// The events of a pass, until they are saved.
    added: Vec<Added>,
    /// What the messages of a pass are about, by number.
    kept: HashMap<u32, Arc<Entry>>,
}

impl<'a> Agent<'a> {
    pub(crate) fn new(node: Pinned<'a>) -> Self {
        Self {
            node,
            log: &node.of.log,
            alerts: &node.of.alerts,
            scratch: None,
            next: None,
            recorded: None,
            added: Vec::new(),
            kept: HashMap::new(),
        }
    }

    pub(crate) fn in_pass(node: Pinned<'a>, scratch: &'a mut Scratch) -> Self {
        Self {
            scratch: Some(scratch),
            ..Self::new(node)
        }
    }

    fn is_in_pass(&self) -> bool {
        self.scratch.is_some()
    }

    pub(crate) fn set_next(&mut self, config: Arc<Config>, found: Found) {
        self.next = Some((config, found));
    }

    /// Reads the log of the time before the start, see `NodeLog::load`.
    pub(crate) fn load_log(&self, retention: u32) -> Vec<Arc<Entry>> {
        self.log.load(self.node, &self.host(), retention)
    }

    /// Keeps these entries for the messages of the pass.
    pub(crate) fn keep(&mut self, entries: &[u32]) {
        let found = self.log.with_numbers(entries).into_iter();
        self.kept
            .extend(found.map(|entry| (entry.event.number, entry)));
    }

    /// Saves the events of the pass.
    pub(crate) fn save(&mut self) {
        for added in std::mem::take(&mut self.added) {
            self.log.save_both(Some(self.node), &added);
        }
    }

    /// The entry of an event, without its number.
    fn entry_of(&self, event: &Event<'_, Arc<Picture>>) -> (log::Event, State) {
        let chart = self.chart(event.chart);
        let texts = Texts {
            rule: event.source.clone(),
            chart_name: chart.name,
            context: chart.context,
            units: event.shown.units().into(),
            summary: event.summary.into(),
            info: event.info.into(),
        };
        let flag = |is_set: bool, flag: u32| if is_set { flag } else { 0 };
        let flags = flag(event.no_clear, flags::NO_CLEAR_NOTIFICATION)
            | flag(event.silenced, flags::SILENCED)
            | flag(event.repeating, flags::IS_REPEATING);
        let entry = log::Event {
            number: 0,
            alert: event.alert,
            event: event.number,
            transition: Uuid::new_v4().into_bytes(),
            global_id: entry::clock_us(),
            name: event.rule.name.as_slice().into(),
            chart: chart.id,
            hash: event.source.hash,
            when: event.time,
            old_status: event.old_status,
            status: event.status,
            old_value: event.old_value,
            value: event.value,
            duration: event.duration.max(0),
            raised_for: 0,
            delay: event.delay,
            due: event.time.saturating_add(event.delay.into()),
            last_repeat: if event.repetition { event.time } else { 0 },
            replaces: 0,
        };
        let state = State {
            flags,
            texts: Some(Arc::new(texts)),
            ..State::default()
        };
        (entry, state)
    }

    fn tell(&self, kind: EventKind, entry: &Entry) {
        if !matches!(kind, EventKind::Repetition) {
            self.alerts.note_event();
        }
        // the thread that makes or deletes a chart has no such jobs
        let is_in_pass = !matches!(kind, EventKind::Outside);
        if is_in_pass {
            round::busy(c::Job::Entry);
        }
        #[cfg(feature = "agent-tests")]
        trace::entry(entry);

        let (event, state) = (&entry.event, entry.now());
        // a child that connects again can change it meanwhile
        let node = self.node.name();
        told::of_entry(&node, event, &state);
        if matches!(kind, EventKind::InPass) {
            let units = state
                .texts
                .as_deref()
                .map_or(&b""[..], |texts| &texts.units);
            let parts: [&[u8]; 10] = [
                b"[",
                &node,
                b"]: Alert event for [",
                &event.chart,
                b".",
                &event.name,
                b"], value [",
                &messages::value_text(event.value, units),
                b"], status [",
                &[event.status.name().as_bytes(), b"]."].concat(),
            ];
            entry::log(c::Severity::Debug, &parts);
        }
        if is_in_pass {
            round::busy(c::Job::Evaluation);
        }
    }

    fn goes_on(&self) -> bool {
        round::goes_on(self.node)
    }

    /// Not once the chart has left the index of the host.
    ///
    /// Nor when a child went offline while the health thread was looking up the number of the alert. C has told of it already
    /// (`netdata_health_detach_all`), and does so after the host is not collected any more. This pass may have taken the notes that
    /// say to look at the charts again when the child is back, so they are made once more: a child that sends the same charts
    /// again would get no alerts.
    fn gets_alerts(&self, chart: ChartRef<'_>) -> bool {
        if !chart.state().is_indexed {
            return false;
        }
        // only this, since `is_online` can wait for the network
        let gets = !round::is_health_thread() || self.node.host().is_collected();
        if !gets {
            chart.note_new();
        }
        gets
    }

    fn log_change_of_silence(&self, name: &[u8], old: u32, new: u32) {
        let is = |flags: u32, flag: Flags| if flags & flag.0 == 0 { "false" } else { "true" };
        let of = |flag| (is(old, flag), is(new, flag));
        let (disabled, silenced) = (of(Flags::DISABLED), of(Flags::SILENCED));
        if disabled.0 == disabled.1 && silenced.0 == silenced.1 {
            return;
        }
        let end = format!(
            "': Disabled {}->{} Silenced {}->{}",
            disabled.0, disabled.1, silenced.0, silenced.1
        );
        let parts: [&[u8]; 5] = [
            b"Alarm silencing changed for host '",
            &self.host(),
            b"' alarm '",
            name,
            end.as_bytes(),
        ];
        entry::log(c::Severity::Info, &parts);
    }
}

impl Agent<'_> {
    /// A chart that the engine names.
    fn chart_of(&self, id: ChartId) -> ChartRef<'_> {
        // SAFETY: the invariant of this type: the chart is valid as long as the engine is locked, or the caller of C has it.
        unsafe { ChartRef::from_ptr(ptr::with_exposed_provenance_mut(id.0 as usize)) }
    }

    /// The charts of a context, in the order in which they were added to it.
    pub(crate) fn charts_in(&self, context: &[u8], visit: &mut dyn FnMut(ChartId)) {
        let Some(context) = self.node.host().context(context) else {
            return;
        };
        for chart in context.instances().filter_map(|instance| instance.chart()) {
            visit(chart_id(chart.get()));
        }
    }
}

impl Node for Agent<'_> {
    type Shown = Arc<Picture>;

    fn clock(&mut self) -> i64 {
        entry::clock()
    }

    fn goes_on(&self) -> bool {
        self.goes_on()
    }

    fn chart(&self, chart: ChartId) -> Chart {
        texts_of(self.chart_of(chart))
    }

    fn labels(&self, chart: ChartId) -> Vec<Label> {
        labels_of(&self.chart_of(chart).labels())
    }

    fn host(&self) -> Vec<u8> {
        self.node.name()
    }

    fn host_labels(&self) -> Vec<Label> {
        labels_of(&self.node.host().labels())
    }

    fn common_labels(&self, a: ChartId, b: ChartId) -> usize {
        self.chart_of(a).common_labels(self.chart_of(b))
    }

    fn collection(&self, chart: ChartId) -> Collection {
        let state = self.chart_of(chart).state();
        Collection {
            every: state.every,
            last: state.last,
            samples: state.samples,
            obsolete: state.is_obsolete,
            labels_version: state.labels_version,
        }
    }

    fn stored(&self, chart: ChartId) -> (i64, i64) {
        self.chart_of(chart).stored()
    }

    fn dimension(&self, chart: ChartId, name: &[u8], reading: Reading) -> Option<f64> {
        let reading = match reading {
            Reading::Stored => netdata_agent::Reading::Stored,
            Reading::Collected => netdata_agent::Reading::Collected,
            Reading::CollectedAt => netdata_agent::Reading::CollectedAt,
        };
        self.chart_of(chart).dimension(name, reading)
    }

    fn chart_variable(&self, chart: ChartId, name: &[u8]) -> Option<f64> {
        self.chart_of(chart).variable(name)
    }

    fn node_variable(&self, name: &[u8]) -> Option<f64> {
        self.node.host().variable(name)
    }

    /// The chart with this id, if it is collected, and then those of the context with this name.
    fn charts_of(&self, name: &[u8], visit: &mut dyn FnMut(ChartId)) {
        let chart = self.node.host().chart(name);
        if let Some(chart) = chart.filter(|chart| chart.get().state().is_shown) {
            visit(chart_id(chart.get()));
        }
        self.charts_in(name, visit);
    }

    fn query(&mut self, alert: &Arc<Picture>, chart: ChartId) -> Answer {
        let mut answer = c::Answer {
            status: i32::from(OK),
            is_empty: false,
            value: f64::NAN,
            after: 0,
            before: 0,
        };
        let (lookup, chart) = (alert.config.lookup(), self.chart_of(chart).as_ptr());
        let scratch = self
            .scratch
            .as_mut()
            .expect("there are queries only in a pass");
        // SAFETY: the texts, the chart and the scratch are valid for the call.
        unsafe { c::nd_health_query(&lookup, chart, scratch.as_ptr(), &mut answer) };
        #[cfg(feature = "agent-tests")]
        trace::lookup(alert.number, &answer);
        Answer {
            value: (answer.status == i32::from(OK)).then_some(answer.value),
            empty: answer.is_empty,
            after: answer.after,
            before: answer.before,
        }
    }

    fn make(&mut self, chart: ChartId, rule: &Shared) -> Option<Made<Arc<Picture>>> {
        let (config, found) = self.next.take()?;
        let id = self.chart(chart).id;
        let (numbers, is_new) = self.log.identify(&who(rule, &id), found);
        let chart = self.chart_of(chart);
        if !self.gets_alerts(chart) {
            return None;
        }
        // Nobody else can have it: alerts of a host are made under the lock of its engine.
        if is_new {
            self.log.take_number();
        }
        let has_no_units = config.rule.definition.units.is_empty();
        let own_units = has_no_units.then(|| chart.texts().units.as_bytes().into());
        let shown = shown_chart(chart, &id);
        let place = self.alerts.next_place();
        Some(Made {
            shown: Arc::new(Picture::new(numbers.alert, place, config, shown, own_units)),
            alert: numbers.alert,
            next_event: numbers.next_event,
        })
    }

    fn texts(
        &mut self,
        alert: &Arc<Picture>,
        summary: Option<&Arc<[u8]>>,
        info: Option<&Arc<[u8]>>,
    ) {
        alert.set_texts(summary, info);
    }

    fn appear(&mut self, alert: &Alert<Arc<Picture>>) {
        let event = self.recorded.take();
        self.alerts
            .add(&alert.shown, &c::AlertState::of(alert), event);
    }

    fn publish(&mut self, alert: &Alert<Arc<Picture>>) {
        let event = self.recorded.take();
        let state = c::AlertState::of(alert);
        let before = Alerts::change(&alert.shown, &state, event);
        if before.flags != state.flags {
            self.log_change_of_silence(&alert.rule().name, before.flags, state.flags);
        }
    }

    fn unmake(&mut self, alert: &Arc<Picture>) {
        self.alerts.remove(alert);
    }

    fn record(&mut self, event: &Event<'_, Arc<Picture>>) -> u32 {
        let is_outside = !self.is_in_pass() && !event.repetition;
        // SAFETY: it has no conditions.
        if is_outside && event.status == Status::Removed && unsafe { c::nd_health_agent_ends() } {
            return 0;
        }
        let (entry, state) = self.entry_of(event);
        if event.repetition {
            let entry = self.log.repeat(entry, state);
            self.tell(EventKind::Repetition, &entry);
            let number = entry.event.number;
            self.kept.insert(number, entry);
            return number;
        }
        let recorded = c::Recorded {
            global_id: entry.global_id,
            transition: entry.transition,
        };
        self.recorded = Some(recorded);
        let added = self.log.add(entry, state);
        let number = added.entry.event.number;
        if self.is_in_pass() {
            self.tell(EventKind::InPass, &added.entry);
            self.added.push(added);
        } else {
            self.tell(EventKind::Outside, &added.entry);
            self.log.save_later(self.node, added);
        }
        number
    }

    #[cfg(feature = "agent-tests")]
    fn resolved(&mut self, alert: &Arc<Picture>, name: &[u8], value: Option<Resolved>) {
        trace::variable(alert.number, name, value);
    }

    #[cfg(feature = "agent-tests")]
    fn evaluated(
        &mut self,
        alert: &Arc<Picture>,
        part: Part,
        result: Result<f64, expression::Error>,
        log: &[u8],
    ) {
        trace::expression(alert.number, part, result.ok(), log);
    }
}

impl c::AlertState {
    fn of<S>(alert: &Alert<S>) -> Self {
        Self {
            status: alert.status as i32,
            old_status: alert.old_status as i32,
            flags: alert.flags.0,
            value: alert.value,
            old_value: alert.old_value,
            changed: alert.changed,
            changed_value: alert.changed_value,
            updated: alert.updated,
            next: alert.next,
            after: alert.after,
            before: alert.before,
            delay_until: alert.delay_until,
            delay_up: alert.delay_up,
            delay_down: alert.delay_down,
            last_delay: alert.last_delay,
            last_repeat: alert.last_repeat,
            repeats: alert.repeats,
        }
    }
}

/// What others see of a chart: made with its first alert. Only who has the lock of the engine calls it.
fn shown_chart(chart: ChartRef<'_>, id: &[u8]) -> Arc<shown::Chart> {
    shown_chart_of(chart).unwrap_or_else(|| {
        let new = Arc::new(shown::Chart::new(id, chart));
        // SAFETY: the caller has the lock, and the chart had nothing. It gets a count of its own, which `forget_chart` takes back.
        unsafe { chart.set_health(Arc::into_raw(new.clone()).cast()) };
        new
    })
}

/// `None` if the chart never had an alert.
pub(crate) fn shown_chart_of(chart: ChartRef<'_>) -> Option<Arc<shown::Chart>> {
    let known: *const shown::Chart = chart.health().cast();
    (!known.is_null()).then(|| {
        // SAFETY: `shown_chart` gave it, and the chart owns a count as long as it exists.
        unsafe {
            Arc::increment_strong_count(known);
            Arc::from_raw(known)
        }
    })
}

pub(crate) fn who<'a>(rule: &'a Shared, chart: &'a [u8]) -> Who<'a> {
    Who {
        name: &rule.source.definition.rule.name,
        chart,
        hash: rule.source.hash,
    }
}

pub(crate) fn terminated(text: &[u8]) -> Vec<u8> {
    [text, b"\0"].concat()
}

/// Where the messages of a pass go.
pub(crate) struct Letters<'a> {
    pub(crate) agent: &'a Agent<'a>,
}

impl Letters<'_> {
    fn log(&self, entry: &Entry, what: &str, end: &str) {
        let event = &entry.event;
        let parts: [&[u8]; 11] = [
            b"[",
            &self.agent.host(),
            b"]: ",
            what.as_bytes(),
            b" notification for alarm '",
            &event.chart,
            b".",
            &event.name,
            b"' status ",
            event.status.name().as_bytes(),
            end.as_bytes(),
        ];
        entry::log(c::Severity::Debug, &parts);
    }

    fn save(&self, entry: &Arc<Entry>) {
        self.agent.log.save(Some(self.agent.node), entry);
    }
}

/// An entry that is not kept is gone from the log since its event: then there is nothing to say about it.
impl Outbox for Letters<'_> {
    fn goes_on(&self) -> bool {
        self.agent.goes_on()
    }

    fn has(&self, reminder: &Reminder) -> bool {
        self.agent.node.has(reminder)
    }

    fn last_sent(&mut self, _alert: u32, entry: u32) -> Option<Status> {
        let status = self.agent.log.last_sent(self.agent.kept.get(&entry)?);
        #[cfg(feature = "agent-tests")]
        trace::last_sent(entry, status);
        status.unwrap_or_default()
    }

    fn not_sent(&mut self, entry: u32, why: Unsent) {
        let Some(entry) = self.agent.kept.get(&entry) else {
            return;
        };
        let reason = match why {
            Unsent::InternalStatus => "internal status",
            Unsent::NoClearNotification => "no-clear-notification",
            Unsent::SameAsLastSent => "same as the last one sent",
            Unsent::NothingToClear => "clear, and nothing sent before",
            Unsent::Silenced => "silenced",
        };
        entry.set(flags::PROCESSED);
        let end = format!(" ({reason})");
        self.log(entry, "Health not sending", &end);
        #[cfg(feature = "agent-tests")]
        trace::notification(entry.event.number, reason);
        self.save(entry);
    }

    fn send(&mut self, message: &Message<'_>) {
        let Some(entry) = self.agent.kept.get(&message.entry) else {
            return;
        };
        // the entry drops its texts as soon as it is saved and decided
        let state = entry.now();
        self.log(entry, "Sending", ".");
        if entry.event.last_repeat != 0 {
            // The rows of the others are saved by now. No message goes before its row.
            self.save(entry);
        }
        let log = self.agent.log;
        if messages::send(self.agent.node.host(), log, entry, &state, message) == Sent::Yes {
            log.note_sent(&entry.event);
        } else {
            entry.set(flags::PROCESSED);
        }
    }
}
