// SPDX-License-Identifier: GPL-3.0-or-later
//! A host of the Agent as the engine sees it, and the place where its messages go.

use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::Arc;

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

use crate::entry::{self, Config, Host, Pinned};
use crate::interface as c;
use crate::log::{Found, NodeLog};
use crate::messages::{self, Sent};
use crate::shown::{self, Alerts, Picture};
use crate::{round, told};

/// The name of a host. Safety: it is valid, or null for the Agent itself.
pub(crate) unsafe fn name_of(host: *mut c::RRDHOST) -> Vec<u8> {
    let mut name: Vec<u8> = Vec::new();
    let context = (&raw mut name).cast();
    // SAFETY: the caller promises it, and the visitor gets what it expects.
    unsafe { c::nd_health_host_name(host, copy_text, context) };
    name
}

/// The texts of a chart as they are now. Safety: it is valid.
pub(crate) unsafe fn texts_of(chart: *mut c::RRDSET) -> Chart {
    let mut texts = Chart::default();
    let context = (&raw mut texts).cast();
    // SAFETY: the caller promises it, and the visitor gets what it expects.
    unsafe { c::nd_health_chart_texts(chart, copy_chart_texts, context) };
    texts
}

/// The engine knows a chart by its address.
pub(crate) fn chart_id(chart: *mut c::RRDSET) -> ChartId {
    ChartId(chart.expose_provenance() as u64)
}

fn chart_of(id: ChartId) -> *mut c::RRDSET {
    ptr::with_exposed_provenance_mut(id.0 as usize)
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

/// A host during one call of C.
///
/// Invariant: the host is valid, and so is each chart that the engine names: it only has charts that it got from C, and C tells
/// it, under its lock, before a chart goes away.
pub(crate) struct Agent<'a> {
    node: Pinned<'a>,
    log: &'a Arc<NodeLog>,
    alerts: &'a Alerts,
    /// For the queries of a pass.
    scratch: *mut c_void,
    is_in_pass: bool,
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
    /// # Safety
    /// The host is valid as long as the value, and `of` is what Rust has of it.
    pub(crate) unsafe fn new(host: *mut c::RRDHOST, of: &'a Host) -> Self {
        Self {
            // SAFETY: the caller promises it.
            node: unsafe { Pinned::new(host, of) },
            log: &of.log,
            alerts: &of.alerts,
            scratch: ptr::null_mut(),
            is_in_pass: false,
            next: None,
            recorded: None,
            added: Vec::new(),
            kept: HashMap::new(),
        }
    }

    /// # Safety
    /// The same, and `scratch` is what `nd_health_query` needs.
    pub(crate) unsafe fn in_pass(
        host: *mut c::RRDHOST,
        of: &'a Host,
        scratch: *mut c_void,
    ) -> Self {
        Self {
            scratch,
            is_in_pass: true,
            // SAFETY: the caller promises it.
            ..unsafe { Self::new(host, of) }
        }
    }

    pub(crate) fn node(&self) -> Pinned<'a> {
        self.node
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
            // SAFETY: it has no conditions.
            global_id: unsafe { c::nd_health_clock_us() },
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
        // SAFETY: the entry is valid for the call.
        c::Entry::with(entry, |entry| unsafe { c::nd_health_trace_entry(entry) });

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
        // SAFETY: the host is valid.
        unsafe { c::nd_health_goes_on(self.node.host()) }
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

/// Collects labels in the `Vec<Label>` that `context` points to.
unsafe extern "C" fn add_label(context: *mut c_void, name: c::Bytes, value: c::Bytes) {
    // SAFETY: the caller of the walk gave the vector and does not use it meanwhile; the texts are valid for this call.
    unsafe {
        let labels = &mut *context.cast::<Vec<Label>>();
        labels.push((name.get().to_vec(), value.get().to_vec()));
    }
}

/// Copies a text to the `Vec<u8>` that `context` points to.
pub(crate) unsafe extern "C" fn copy_text(context: *mut c_void, text: c::Bytes) {
    // SAFETY: the caller of the function gave the vector and does not use it meanwhile; the text is valid for this call.
    unsafe { *context.cast::<Vec<u8>>() = text.get().to_vec() };
}

/// Copies the texts of a chart to the `Chart` that `context` points to.
unsafe extern "C" fn copy_chart_texts(context: *mut c_void, texts: *const c::ChartTexts) {
    // SAFETY: the caller of the function gave the `Chart` and does not use it meanwhile; the texts are valid for this call.
    unsafe {
        let texts = &*texts;
        *context.cast::<Chart>() = Chart {
            id: texts.id.get().into(),
            name: texts.name.get().into(),
            context: texts.context.get().into(),
            family: texts.family.get().into(),
        };
    }
}

/// Calls the visitor that `context` points to.
unsafe extern "C" fn visit_chart(context: *mut c_void, chart: *mut c::RRDSET) {
    // SAFETY: the caller of the walk gave the visitor and does not use it meanwhile.
    let visit = unsafe { &mut *context.cast::<&mut dyn FnMut(ChartId)>() };
    visit(chart_id(chart));
}

/// A value that C writes only when it returns `true`.
fn written(read: impl FnOnce(*mut f64) -> bool) -> Option<f64> {
    let mut value = 0.0;
    read(&mut value).then_some(value)
}

impl Node for Agent<'_> {
    type Shown = Arc<Picture>;

    fn clock(&mut self) -> i64 {
        // SAFETY: it has no conditions.
        unsafe { c::nd_health_clock() }
    }

    fn goes_on(&self) -> bool {
        self.goes_on()
    }

    fn chart(&self, chart: ChartId) -> Chart {
        // SAFETY: the chart is valid.
        unsafe { texts_of(chart_of(chart)) }
    }

    fn labels(&self, chart: ChartId) -> Vec<Label> {
        let mut labels: Vec<Label> = Vec::new();
        let context = (&raw mut labels).cast();
        // SAFETY: the chart is valid, and the visitor gets what it expects.
        unsafe { c::nd_health_chart_labels(chart_of(chart), add_label, context) };
        labels
    }

    fn host(&self) -> Vec<u8> {
        self.node.name()
    }

    fn host_labels(&self) -> Vec<Label> {
        let mut labels: Vec<Label> = Vec::new();
        let context = (&raw mut labels).cast();
        // SAFETY: the host is valid, and the visitor gets what it expects.
        unsafe { c::nd_health_host_labels(self.node.host(), add_label, context) };
        labels
    }

    fn common_labels(&self, a: ChartId, b: ChartId) -> usize {
        // SAFETY: both charts are valid.
        unsafe { c::nd_health_common_labels(chart_of(a), chart_of(b)) }
    }

    fn collection(&self, chart: ChartId) -> Collection {
        // SAFETY: the chart is valid.
        let state = unsafe { c::nd_health_chart_state(chart_of(chart)) };
        Collection {
            every: state.every,
            last: state.last,
            samples: state.samples,
            obsolete: state.is_obsolete,
            labels_version: state.labels_version,
        }
    }

    fn stored(&self, chart: ChartId) -> (i64, i64) {
        let (mut first, mut last) = (0, 0);
        // SAFETY: the chart is valid, and C writes both numbers.
        unsafe { c::nd_health_chart_stored(chart_of(chart), &mut first, &mut last) };
        (first, last)
    }

    fn dimension(&self, chart: ChartId, name: &[u8], reading: Reading) -> Option<f64> {
        let (chart, name) = (chart_of(chart), c::Bytes::of(name));
        let reading = match reading {
            Reading::Stored => c::Reading::Stored,
            Reading::Collected => c::Reading::Collected,
            Reading::CollectedAt => c::Reading::CollectedAt,
        };
        // SAFETY: the chart and the name are valid.
        written(|value| unsafe { c::nd_health_dimension(chart, name, reading, value) })
    }

    fn chart_variable(&self, chart: ChartId, name: &[u8]) -> Option<f64> {
        let (chart, name) = (chart_of(chart), c::Bytes::of(name));
        // SAFETY: the chart and the name are valid.
        written(|value| unsafe { c::nd_health_chart_variable(chart, name, value) })
    }

    fn node_variable(&self, name: &[u8]) -> Option<f64> {
        let name = c::Bytes::of(name);
        // SAFETY: the host and the name are valid.
        written(|value| unsafe { c::nd_health_host_variable(self.node.host(), name, value) })
    }

    fn charts_of(&self, name: &[u8], mut visit: &mut dyn FnMut(ChartId)) {
        let name = terminated(name);
        let context = (&raw mut visit).cast();
        // SAFETY: the host and the name are valid, and the visitor gets what it expects.
        unsafe {
            c::nd_health_charts_of(self.node.host(), name.as_ptr().cast(), visit_chart, context)
        }
    }

    fn query(&mut self, alert: &Arc<Picture>, chart: ChartId) -> Answer {
        let mut answer = c::Answer {
            has_failed: false,
            is_empty: false,
            value: f64::NAN,
            after: 0,
            before: 0,
        };
        let (lookup, chart) = (alert.config.lookup(), chart_of(chart));
        // SAFETY: the texts and the chart are valid, and there are queries only in a pass, which has the scratch.
        unsafe { c::nd_health_query(alert.number, &lookup, chart, self.scratch, &mut answer) };
        Answer {
            value: (!answer.has_failed).then_some(answer.value),
            empty: answer.is_empty,
            after: answer.after,
            before: answer.before,
        }
    }

    fn make(&mut self, chart: ChartId, rule: &Shared) -> Option<Made<Arc<Picture>>> {
        let (config, found) = self.next.take()?;
        let id = self.chart(chart).id;
        let (numbers, is_new) = self.log.identify(&who(rule, &id), found);
        // SAFETY: the host and the chart are valid.
        if !unsafe { c::nd_health_gets_alerts(self.node.host(), chart_of(chart)) } {
            return None;
        }
        // Nobody else can have it: alerts of a host are made under the lock of its engine.
        if is_new {
            self.log.take_number();
        }
        let own_units = config.rule.definition.units.is_empty().then(|| {
            let mut units = Vec::new();
            // SAFETY: the chart is valid, and the visitor gets what it expects.
            unsafe {
                c::nd_health_chart_units(chart_of(chart), copy_text, (&raw mut units).cast())
            };
            units.into()
        });
        let shown = shown_chart(chart_of(chart), &id);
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
        let is_outside = !self.is_in_pass && !event.repetition;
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
        if self.is_in_pass {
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
        let name = terminated(name);
        let source = value.map(|resolved| terminated(resolved.source.as_bytes()));
        let source = source.as_ref().map_or(ptr::null(), Vec::as_ptr);
        let number = value.map_or(f64::NAN, |resolved| resolved.value);
        let chart = value.map_or(ptr::null_mut(), |resolved| chart_of(resolved.chart));
        // SAFETY: the texts are valid, and so is the chart: in a test nobody deletes it meanwhile.
        unsafe {
            c::nd_health_trace_variable(
                alert.number,
                name.as_ptr().cast(),
                number,
                source.cast(),
                chart,
            );
        }
    }

    #[cfg(feature = "agent-tests")]
    fn evaluated(
        &mut self,
        alert: &Arc<Picture>,
        part: Part,
        result: Result<f64, expression::Error>,
        log: &[u8],
    ) {
        let part = match part {
            Part::Calculation => c"calc",
            Part::Warning => c"warn",
            Part::Critical => c"crit",
        };
        let log = terminated(log);
        let error = result.map_or(log.as_ptr().cast(), |_| ptr::null());
        let value = result.unwrap_or(f64::NAN);
        // SAFETY: the texts are valid.
        unsafe { c::nd_health_trace_expression(alert.number, part.as_ptr(), value, error) }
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
fn shown_chart(chart: *mut c::RRDSET, id: &[u8]) -> Arc<shown::Chart> {
    // SAFETY: the chart is valid.
    let known: *const shown::Chart = unsafe { c::nd_health_shown_chart(chart) }.cast();
    if known.is_null() {
        let new = Arc::new(shown::Chart::new(id, chart));
        // SAFETY: the chart is valid, and gets a count of its own, which `Host::forget_chart` takes back.
        unsafe { c::nd_health_set_shown_chart(chart, Arc::into_raw(new.clone()).cast()) };
        return new;
    }
    // SAFETY: the chart owns a count as long as it exists.
    unsafe {
        Arc::increment_strong_count(known);
        Arc::from_raw(known)
    }
}

pub(crate) fn who<'a>(rule: &'a Shared, chart: &'a [u8]) -> Who<'a> {
    Who {
        name: &rule.source.definition.rule.name,
        chart,
        hash: rule.source.hash,
    }
}

#[cfg(feature = "agent-tests")]
impl c::Entry {
    pub(crate) fn with<T>(entry: &Entry, call: impl FnOnce(&Self) -> T) -> T {
        let state = entry.now();
        call(&Self::of(&entry.event, &state))
    }

    /// Valid as long as the arguments.
    fn of(event: &log::Event, state: &State) -> Self {
        let texts = state.texts.as_deref();
        let text = |get: for<'a> fn(&'a Texts) -> &'a [u8]| c::Bytes::of(texts.map_or(&[], get));
        Self {
            number: event.number,
            alert: event.alert,
            event: event.event,
            global_id: event.global_id,
            transition: event.transition,
            hash: event.hash,
            name: c::Bytes::of(&event.name),
            chart: c::Bytes::of(&event.chart),
            when: event.when,
            old_status: event.old_status as i32,
            status: event.status as i32,
            old_value: event.old_value,
            value: event.value,
            duration: event.duration,
            raised_for: event.raised_for,
            delay: event.delay,
            due: event.due,
            replaces: event.replaces,
            replaced_by: state.updated_by,
            last_repeat: event.last_repeat,
            flags: state.flags,
            sent_at: state.sent_at,
            exit_code: state.exit_code,
            chart_name: text(|texts| &texts.chart_name),
            context: text(|texts| &texts.context),
            units: text(|texts| &texts.units),
            summary: text(|texts| &texts.summary),
            info: text(|texts| &texts.info),
            class: text(|texts| &texts.rule.definition.class),
            component: text(|texts| &texts.rule.definition.component),
            r#type: text(|texts| &texts.rule.definition.kind),
            exec: text(|texts| &texts.rule.definition.exec),
            recipient: text(|texts| &texts.rule.definition.recipient),
            source: text(|texts| &texts.rule.place),
        }
    }
}

pub(crate) fn terminated(text: &[u8]) -> Vec<u8> {
    [text, b"\0"].concat()
}

/// Where the messages of a pass go.
pub(crate) struct Letters<'a> {
    pub(crate) agent: &'a Agent<'a>,
    pub(crate) host: &'a Host,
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
        // SAFETY: the host is valid.
        unsafe { self.host.has(self.agent.node.host(), reminder) }
    }

    fn last_sent(&mut self, _alert: u32, entry: u32) -> Option<Status> {
        let status = self.agent.log.last_sent(self.agent.kept.get(&entry)?);
        #[cfg(feature = "agent-tests")]
        {
            let found = status.unwrap_or_default();
            let number = found.map_or(0, |status| status as i32);
            // SAFETY: it has no conditions.
            unsafe {
                c::nd_health_trace_last_sent(entry, status.is_err(), found.is_some(), number)
            };
        }
        status.unwrap_or_default()
    }

    fn not_sent(&mut self, entry: u32, why: Unsent) {
        let Some(entry) = self.agent.kept.get(&entry) else {
            return;
        };
        let reason: &CStr = match why {
            Unsent::InternalStatus => c"internal status",
            Unsent::NoClearNotification => c"no-clear-notification",
            Unsent::SameAsLastSent => c"same as the last one sent",
            Unsent::NothingToClear => c"clear, and nothing sent before",
            Unsent::Silenced => c"silenced",
        };
        entry.set(flags::PROCESSED);
        let end = format!(" ({})", reason.to_string_lossy());
        self.log(entry, "Health not sending", &end);
        #[cfg(feature = "agent-tests")]
        // SAFETY: the text is valid for the call.
        unsafe {
            c::nd_health_trace_notification(entry.event.number, reason.as_ptr());
        }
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
        // SAFETY: the host is valid.
        if unsafe { messages::send(self.agent.node.host(), log, entry, &state, message) }
            == Sent::Yes
        {
            log.note_sent(&entry.event);
        } else {
            entry.set(flags::PROCESSED);
        }
    }
}
