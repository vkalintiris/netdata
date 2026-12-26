// SPDX-License-Identifier: GPL-3.0-or-later
//! A host of the Agent as the engine sees it, and the place where its messages go.

use std::ffi::{CStr, c_void};
use std::ptr;

use netdata_health_engine::engine::{
    Alert, Answer, Chart, ChartId, Collection, Event, Handle, Made, Message, Node, Outbox, Reading,
    Reminder, Shared, Status, Unsent,
};
use netdata_health_engine::pattern::Label;
#[cfg(feature = "agent-tests")]
use netdata_health_engine::{
    engine::{Part, Resolved},
    expression,
};

use crate::entry::Host;
use crate::interface as c;

/// The engine knows a chart by its address.
pub(crate) fn chart_id(chart: *mut c::RRDSET) -> ChartId {
    ChartId(chart.expose_provenance() as u64)
}

fn chart_of(id: ChartId) -> *mut c::RRDSET {
    ptr::with_exposed_provenance_mut(id.0 as usize)
}

fn alert_of(handle: Handle) -> *mut c::RRDCALC {
    ptr::with_exposed_provenance_mut(handle.0 as usize)
}

fn terminated(text: &[u8]) -> Vec<u8> {
    [text, b"\0"].concat()
}

/// A host during one call of C.
///
/// Invariant: the host is valid, and so is each chart and each alert that the engine names: it only has charts and alerts that
/// it got from C, and C tells it, under its lock, before a chart goes away.
pub(crate) struct Agent {
    host: *mut c::RRDHOST,
    /// For the queries of a pass.
    scratch: *mut c_void,
    is_in_pass: bool,
    /// What the next alert is made from.
    next: Option<(*mut c::RRD_ALERT_PROTOTYPE, c::Known)>,
    /// The last event, until its alert is published.
    recorded: Option<(Handle, c::Recorded)>,
}

impl Agent {
    /// # Safety
    /// The host is valid as long as the value.
    pub(crate) unsafe fn new(host: *mut c::RRDHOST) -> Self {
        Self {
            host,
            scratch: ptr::null_mut(),
            is_in_pass: false,
            next: None,
            recorded: None,
        }
    }

    /// # Safety
    /// The same, and `scratch` is what `nd_health_query` needs.
    pub(crate) unsafe fn in_pass(host: *mut c::RRDHOST, scratch: *mut c_void) -> Self {
        Self {
            scratch,
            is_in_pass: true,
            // SAFETY: the caller promises it.
            ..unsafe { Self::new(host) }
        }
    }

    pub(crate) fn host_stays(&self) -> bool {
        // SAFETY: the host is valid.
        unsafe { c::nd_health_host_stays(self.host) }
    }

    pub(crate) fn find(
        &self,
        chart: *mut c::RRDSET,
        prototype: *mut c::RRD_ALERT_PROTOTYPE,
    ) -> c::Known {
        // SAFETY: the host and the chart are valid, and the prototype lives as long as the rules that the caller holds.
        unsafe { c::nd_health_find(self.host, chart, prototype) }
    }

    pub(crate) fn set_next(&mut self, prototype: *mut c::RRD_ALERT_PROTOTYPE, known: c::Known) {
        self.next = Some((prototype, known));
    }

    pub(crate) fn keep(&self, entries: &[u32]) {
        // SAFETY: the host and the numbers are valid.
        unsafe { c::nd_health_keep(self.host, entries.as_ptr(), entries.len()) }
    }

    pub(crate) fn save(&self) {
        // SAFETY: the host is valid.
        unsafe { c::nd_health_save(self.host) }
    }

    pub(crate) fn end_pass(&self) {
        // SAFETY: the host is valid.
        unsafe { c::nd_health_end_pass(self.host) }
    }

    fn goes_on(&self) -> bool {
        // SAFETY: the host is valid.
        unsafe { c::nd_health_goes_on(self.host) }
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
unsafe extern "C" fn copy_text(context: *mut c_void, text: c::Bytes) {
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

impl Node for Agent {
    fn clock(&mut self) -> i64 {
        // SAFETY: it has no conditions.
        unsafe { c::nd_health_clock() }
    }

    fn goes_on(&self) -> bool {
        self.goes_on()
    }

    fn chart(&self, chart: ChartId) -> Chart {
        let mut texts = Chart::default();
        let context = (&raw mut texts).cast();
        // SAFETY: the chart is valid, and the visitor gets what it expects.
        unsafe { c::nd_health_chart_texts(chart_of(chart), copy_chart_texts, context) };
        texts
    }

    fn labels(&self, chart: ChartId) -> Vec<Label> {
        let mut labels: Vec<Label> = Vec::new();
        let context = (&raw mut labels).cast();
        // SAFETY: the chart is valid, and the visitor gets what it expects.
        unsafe { c::nd_health_chart_labels(chart_of(chart), add_label, context) };
        labels
    }

    fn host(&self) -> Vec<u8> {
        let mut name: Vec<u8> = Vec::new();
        let context = (&raw mut name).cast();
        // SAFETY: the host is valid, and the visitor gets what it expects.
        unsafe { c::nd_health_host_name(self.host, copy_text, context) };
        name
    }

    fn host_labels(&self) -> Vec<Label> {
        let mut labels: Vec<Label> = Vec::new();
        let context = (&raw mut labels).cast();
        // SAFETY: the host is valid, and the visitor gets what it expects.
        unsafe { c::nd_health_host_labels(self.host, add_label, context) };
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
        written(|value| unsafe { c::nd_health_host_variable(self.host, name, value) })
    }

    fn charts_of(&self, name: &[u8], mut visit: &mut dyn FnMut(ChartId)) {
        let name = terminated(name);
        let context = (&raw mut visit).cast();
        // SAFETY: the host and the name are valid, and the visitor gets what it expects.
        unsafe { c::nd_health_charts_of(self.host, name.as_ptr().cast(), visit_chart, context) }
    }

    fn query(&mut self, alert: Handle, chart: ChartId) -> Answer {
        // SAFETY: the alert and its chart are valid, and there are queries only in a pass, which has the scratch.
        let answer = unsafe { c::nd_health_query(alert_of(alert), chart_of(chart), self.scratch) };
        Answer {
            value: (!answer.has_failed).then_some(answer.value),
            empty: answer.is_empty,
            after: answer.after,
            before: answer.before,
        }
    }

    fn make(&mut self, chart: ChartId, _rule: &Shared) -> Option<Made> {
        let (prototype, known) = self.next.take()?;
        // SAFETY: the host and the chart are valid, and the caller of `set_next` holds the prototype.
        let made = unsafe { c::nd_health_make(self.host, chart_of(chart), prototype, known) };
        (!made.alert.is_null()).then(|| Made {
            handle: Handle(made.alert.expose_provenance() as u64),
            alert: made.id,
            next_event: made.next_event,
        })
    }

    fn texts(&mut self, alert: Handle, summary: &[u8], info: &[u8]) {
        let (summary, info) = (c::Bytes::of(summary), c::Bytes::of(info));
        // SAFETY: the alert and the texts are valid.
        unsafe { c::nd_health_set_texts(alert_of(alert), summary, info) }
    }

    fn publish(&mut self, alert: &Alert) {
        let state = c::AlertState {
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
        };
        let recorded = self.recorded.take();
        let event = recorded.filter(|(of, _)| *of == alert.handle);
        let event = event
            .as_ref()
            .map_or(ptr::null(), |(_, event)| ptr::from_ref(event));
        // SAFETY: the host, the alert, its state and the event are valid.
        unsafe { c::nd_health_publish(self.host, alert_of(alert.handle), &state, event) }
    }

    fn unmake(&mut self, alert: Handle) {
        self.recorded = None;
        // SAFETY: the host and the alert are valid, and the engine does not use the alert any more.
        unsafe { c::nd_health_unmake(self.host, alert_of(alert)) }
    }

    fn record(&mut self, event: &Event<'_>) -> u32 {
        let kind = if event.repetition {
            c::EventKind::Repetition
        } else if self.is_in_pass {
            c::EventKind::InPass
        } else {
            c::EventKind::Outside
        };
        let given = c::Event {
            kind,
            time: event.time,
            old_status: event.old_status as i32,
            status: event.status as i32,
            old_value: event.old_value,
            value: event.value,
            duration: event.duration,
            delay: event.delay,
            is_silenced: event.silenced,
            no_clear_notification: event.no_clear,
            is_repeating: event.repeating,
        };
        // SAFETY: the host, the alert and the event are valid.
        let recorded = unsafe { c::nd_health_record(self.host, alert_of(event.handle), &given) };
        // a repetition is no change that others know the alert by
        if !event.repetition {
            self.recorded = Some((event.handle, recorded));
        }
        recorded.entry
    }

    #[cfg(feature = "agent-tests")]
    fn resolved(&mut self, alert: Handle, name: &[u8], value: Option<Resolved>) {
        let name = terminated(name);
        let source = value.map(|resolved| terminated(resolved.source.as_bytes()));
        let source = source.as_ref().map_or(ptr::null(), Vec::as_ptr);
        let number = value.map_or(f64::NAN, |resolved| resolved.value);
        let chart = value.map_or(ptr::null_mut(), |resolved| chart_of(resolved.chart));
        // SAFETY: the alert and the texts are valid, and so is the chart: in a test nobody deletes it meanwhile.
        unsafe {
            c::nd_health_trace_variable(
                alert_of(alert),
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
        alert: Handle,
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
        // SAFETY: the alert and the texts are valid.
        unsafe { c::nd_health_trace_expression(alert_of(alert), part.as_ptr(), value, error) }
    }
}

/// Where the messages of a pass go.
pub(crate) struct Letters<'a> {
    pub(crate) agent: &'a Agent,
    pub(crate) host: &'a Host,
}

impl Outbox for Letters<'_> {
    fn goes_on(&self) -> bool {
        self.agent.goes_on()
    }

    fn has(&self, reminder: &Reminder) -> bool {
        self.host.has(reminder)
    }

    fn last_sent(&mut self, _alert: u32, entry: u32) -> Option<Status> {
        // SAFETY: the host is valid.
        let status = unsafe { c::nd_health_last_sent(self.agent.host, entry) };
        let all = [
            Status::Removed,
            Status::Undefined,
            Status::Uninitialized,
            Status::Clear,
            Status::Warning,
            Status::Critical,
        ];
        all.into_iter().find(|known| *known as i32 == status)
    }

    fn not_sent(&mut self, entry: u32, why: Unsent) {
        let reason: &CStr = match why {
            Unsent::InternalStatus => c"internal status",
            Unsent::NoClearNotification => c"no-clear-notification",
            Unsent::SameAsLastSent => c"same as the last one sent",
            Unsent::NothingToClear => c"clear, and nothing sent before",
            Unsent::Silenced => c"silenced",
        };
        // SAFETY: the host and the text are valid.
        unsafe { c::nd_health_not_sent(self.agent.host, entry, reason.as_ptr()) }
    }

    fn send(&mut self, message: &Message<'_>) {
        let expression = terminated(message.expression);
        let log = terminated(message.log);
        let warnings = terminated(&message.warnings.list);
        let criticals = terminated(&message.criticals.list);
        let given = c::Message {
            expression: expression.as_ptr().cast(),
            log: log.as_ptr().cast(),
            raised_for: message.raised_for,
            warning_count: message.warnings.count,
            critical_count: message.criticals.count,
            warnings: warnings.as_ptr().cast(),
            criticals: criticals.as_ptr().cast(),
        };
        // SAFETY: the host and the message are valid.
        unsafe { c::nd_health_send(self.agent.host, message.entry, &given) }
    }
}
