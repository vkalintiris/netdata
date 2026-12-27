// SPDX-License-Identifier: GPL-3.0-or-later
//! What the alert engine in Rust and the Agent's C code call of each other. `build.rs` makes `netdata-health-engine.h` from
//! `src/interface.rs`, with all of its comments. The C side is `src/health/health-rust.c` and
//! `src/health/health-configuration.c`.
//!
//! The rules for both sides:
//! - A function that is named `netdata_health_*` is written in Rust and called by C, one that is named `nd_health_*` the other
//!   way round.
//! - Rust has the rules: it reads the files, and C passes on what people do on the configuration page.
//! - Each host has an engine with its own lock. The order of the locks: charts, engine, index of the alerts, alerts of a chart,
//!   log. So who calls `netdata_health_*` MUST NOT hold any of them but that of the charts. The lock of the rules is held
//!   during `nd_health_config_*`, and that of the configuration while C visits what is in it: neither during another call.
//! - C keeps an `RRDCALC` for each alert, for everybody who reads alerts. Rust decides what is in it.
//! - Every pointer is valid for the call that receives it and never null, unless its comment says more. A text has no NUL
//!   inside. The pointer of `Bytes` may be null when the length is 0.
//! - A chart that has alerts stays valid while the engine is locked: before it is freed, its alerts are detached.
//! - A status has the number that it has in `RRDCALC_STATUS`. Times are seconds since 1970, 0 for never.
//! - A panic stops the Agent, with a stack trace in its log: an engine that lost count of its alerts would use freed charts. No
//!   function here lets a panic out, as `extern "C"` functions of Rust never do.
use crate::{configuration, entry, silencers};
use netdata_health_engine::silencers::{Silence, Subject};
use std::ffi::{c_char, c_void};

/// Declares types of the Agent that Rust only passes on, with their names in C.
macro_rules! agent_types {
    ($($(#[$attribute:meta])* $name:ident = struct $tag:ident;)*) => {$(
        $(#[$attribute])*
        #[allow(clippy::upper_case_acronyms, non_camel_case_types)]
        #[repr(C)]
        pub struct $name {
            _body: core::cell::UnsafeCell<[u8; 0]>,
            _marker: core::marker::PhantomData<(*mut u8, core::marker::PhantomPinned)>,
        }
    )*};
}

agent_types! {
    RRDHOST = struct rrdhost;
    RRDSET = struct rrdset;
    RRDCALC = struct rrdcalc;
    RRD_ALERT_CONFIG = struct rrd_alert_config;
}

/// Text without a terminator.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Bytes {
    pub data: *const u8,
    pub len: usize,
}

impl Bytes {
    pub(crate) fn of(value: &[u8]) -> Self {
        Self {
            data: value.as_ptr(),
            len: value.len(),
        }
    }

    /// # Safety
    /// The bytes must stay valid and unchanged for `'a`.
    pub(crate) unsafe fn get<'a>(self) -> &'a [u8] {
        if self.len == 0 {
            return &[];
        }
        // SAFETY: the pointer may be null only when the length is 0; the caller has the rest.
        unsafe { std::slice::from_raw_parts(self.data, self.len) }
    }
}

/// Where the alerts come from, as `netdata.conf` says it.
#[repr(C)]
pub struct Settings {
    /// The `health.d` of the user, and that of the package. The latter is empty if its alerts are not wanted.
    pub user_directory: Bytes,
    pub stock_directory: Bytes,
    /// For the rules that name none.
    pub program: Bytes,
    pub recipient: Bytes,
    pub repeat_warning: u32,
    pub repeat_critical: u32,
    /// A pattern for the names of the alerts that are used.
    pub enabled_alerts: Bytes,
}

/// An expression of a rule. Both are empty if the rule has none.
#[repr(C)]
pub struct Formula {
    pub source: Bytes,
    /// With all its parentheses. Empty too if a number of `green` or `red` has broken the expression.
    pub printed: Bytes,
}

/// A rule of a file or of the dashboard. A text that is not given is empty.
#[repr(C)]
pub struct Definition {
    /// Its identity in the database and in Cloud.
    pub hash: [u8; 16],
    pub name: Bytes,
    /// `on` is the context of charts, not the id or the name of one chart.
    pub is_template: bool,
    pub on: Bytes,
    pub host_labels: Bytes,
    pub chart_labels: Bytes,
    pub exec: Bytes,
    pub recipient: Bytes,
    pub class: Bytes,
    pub component: Bytes,
    pub r#type: Bytes,
    /// The line and the file.
    pub source: Bytes,
    pub units: Bytes,
    pub summary: Bytes,
    pub info: Bytes,
    /// Seconds between two evaluations.
    pub every: i32,
    /// The seconds of the query relative to `before`, 0 for no query. The next ones, up to `options`, say what it is.
    pub after: i32,
    pub before: i32,
    pub dimensions: Bytes,
    /// The names of C, such as `average`, `>=`, `min2max` and `samples`.
    pub time_group: Bytes,
    pub comparison: Bytes,
    pub dimension_group: Bytes,
    pub data_source: Bytes,
    /// What the condition of the group compares with, not a number if that is nothing, or something else.
    pub operand: f64,
    /// The condition as it was written.
    pub condition: Bytes,
    /// The bits of `RRDR_OPTIONS`.
    pub options: u64,
    pub calculation: Formula,
    pub warning: Formula,
    pub critical: Formula,
    /// No message when the alert is clear again.
    pub no_clear_notification: bool,
    pub delay_up: i32,
    pub delay_down: i32,
    pub delay_max: i32,
    pub delay_multiplier: f32,
    /// The rule says how often to repeat. The numbers are there without it, too: seconds, 0 for never.
    pub has_own_repeat: bool,
    pub repeat_warning: u32,
    pub repeat_critical: u32,
}

/// Who wrote a rule.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum Author {
    Stock,
    User,
    /// Somebody on the dashboard.
    Dashboard,
}

/// What the configuration page asks for, as `DYNCFG_CMDS`.
#[expect(dead_code, reason = "C makes the values")]
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Command {
    Schema,
    Get,
    Test,
    Add,
    Update,
    Remove,
    Enable,
    Disable,
    /// The payload as the text of a file.
    ToFile,
    Restart,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum Severity {
    Info,
    Warning,
    Error,
}

/// Whether an alert has a name.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum Taken {
    No,
    Yes,
    /// The files are being read again.
    Unknown,
}

/// What came out of a pass.
#[repr(C)]
#[derive(Default)]
pub struct Outcome {
    /// When the next alert is due, 0 if none is.
    pub next: i64,
    /// All alerts were looked at. Without it, the numbers below say nothing.
    pub is_complete: bool,
    /// How many alerts have each status.
    pub clear: u32,
    pub warning: u32,
    pub critical: u32,
    pub undefined: u32,
    pub uninitialized: u32,
}

/// The texts of a chart at one moment.
#[repr(C)]
pub struct ChartTexts {
    pub id: Bytes,
    pub name: Bytes,
    pub context: Bytes,
    pub family: Bytes,
}

/// How a chart is collected.
#[repr(C)]
pub struct ChartState {
    /// Seconds between two samples.
    pub every: i32,
    /// Another number when the labels of the chart are others.
    pub labels_version: u32,
    /// The time of the last sample.
    pub last: i64,
    pub samples: u64,
    /// The chart is not collected any more.
    pub is_obsolete: bool,
}

/// Which number of a dimension.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum Reading {
    /// The last value in the database.
    Stored,
    /// The last value that was collected.
    Collected,
    /// The time of that.
    CollectedAt,
}

/// The answer to the `lookup` of a rule.
#[repr(C)]
pub struct Answer {
    pub has_failed: bool,
    /// There is no sample in the time asked for.
    pub is_empty: bool,
    pub value: f64,
    /// The time that the value is about.
    pub after: i64,
    pub before: i64,
}

/// What the log knows about an alert, also from before a restart.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Known {
    /// It is from the log in memory, not from the database.
    pub is_from_log: bool,
    /// The number of the alert, 0 if there was none.
    pub alert: u32,
    pub next_event: u32,
}

/// A new alert.
#[repr(C)]
pub struct Made {
    /// Null if the chart gets none.
    pub alert: *mut RRDCALC,
    pub id: u32,
    pub next_event: u32,
}

/// All that others see of an alert, but its texts.
#[repr(C)]
pub struct AlertState {
    pub status: i32,
    pub old_status: i32,
    /// With the bits of `RRDCALC_FLAGS`.
    pub flags: u32,
    pub value: f64,
    pub old_value: f64,
    /// The last change of the status, and the value at that time.
    pub changed: i64,
    pub changed_value: f64,
    pub updated: i64,
    pub next: i64,
    /// The time that the last query was about.
    pub after: i64,
    pub before: i64,
    pub delay_until: i64,
    pub delay_up: i32,
    pub delay_down: i32,
    pub last_delay: i32,
    pub last_repeat: i64,
    pub repeats: u32,
}

/// When an event of an alert happens.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum EventKind {
    /// An alert is made or removed, on any thread: the row is saved later, by another thread.
    Outside,
    /// The status changes in a pass: `nd_health_save` saves the row.
    InPass,
    /// One more message for an alert that stays raised, in a pass. It is no entry of the log.
    Repetition,
}

/// An event of an alert. The rest of its entry in the log comes from the `RRDCALC`.
#[repr(C)]
pub struct Event {
    pub kind: EventKind,
    pub time: i64,
    pub old_status: i32,
    pub status: i32,
    pub old_value: f64,
    pub value: f64,
    /// Seconds with the old status.
    pub duration: i64,
    /// Seconds that the message waits.
    pub delay: i32,
    pub is_silenced: bool,
    pub no_clear_notification: bool,
    /// The alert has a `repeat`.
    pub is_repeating: bool,
}

/// What the log made of an event.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Recorded {
    /// The number of the entry.
    pub entry: u32,
    pub global_id: u64,
    pub transition: [u8; 16],
}

/// What a message says beside its entry of the log. The texts end with a NUL.
#[repr(C)]
pub struct Message {
    /// The expression that raised the alert.
    pub expression: *const c_char,
    /// The names in it with their values, or what is wrong with it.
    pub log: *const c_char,
    pub raised_for: u32,
    /// How many other alerts of the host have this status, and as many of them as fit in an argument of the script:
    /// `name=time,...`.
    pub warning_count: usize,
    pub critical_count: usize,
    pub warnings: *const c_char,
    pub criticals: *const c_char,
}

/// What a name in an expression stands for. The texts are valid as long as the value.
#[repr(C)]
pub struct Meaning {
    pub value: f64,
    /// In words, for users.
    pub source: Bytes,
    /// The id and the context of the chart that has the value.
    pub chart: Bytes,
    pub context: Bytes,
    /// How many values there were to choose from.
    pub candidates: usize,
}

/// Takes the name and the value of a label. `context` is what the caller of the function gave with it.
pub type LabelVisitor = unsafe extern "C" fn(context: *mut c_void, name: Bytes, value: Bytes);

/// Takes a text. `context` is what the caller of the function gave with it.
pub type TextVisitor = unsafe extern "C" fn(context: *mut c_void, text: Bytes);

/// Takes the type, the component, the class and the recipient of an alert. `context` is what the caller of the function gave
/// with it.
pub type AlertVisitor = unsafe extern "C" fn(
    context: *mut c_void,
    r#type: Bytes,
    component: Bytes,
    class: Bytes,
    recipient: Bytes,
);

/// Takes a rule, for a test. `context` is what the caller of the function gave with it.
#[cfg(feature = "agent-tests")]
pub type RuleVisitor = unsafe extern "C" fn(context: *mut c_void, definition: *const Definition);

/// What became of an expression, for a test.
#[cfg(feature = "agent-tests")]
#[repr(C)]
pub struct Played {
    /// Without an expression there is only the place where the parser stopped.
    pub is_expression: bool,
    pub stopped_at: usize,
    pub source: Bytes,
    pub printed: Bytes,
    pub has_value: bool,
    pub value: f64,
    pub log: Bytes,
}

/// Takes what became of an expression, for a test. `context` is what the caller of the function gave with it.
#[cfg(feature = "agent-tests")]
pub type PlayedVisitor = unsafe extern "C" fn(context: *mut c_void, played: *const Played);

/// Takes the texts of a chart. `context` is what the caller of the function gave with it.
pub type ChartTextsVisitor = unsafe extern "C" fn(context: *mut c_void, texts: *const ChartTexts);

/// Takes the meaning of a name. `context` is what the caller of the function gave with it.
pub type MeaningVisitor = unsafe extern "C" fn(context: *mut c_void, meaning: *const Meaning);

/// Takes a chart, which is valid for the call. `context` is what the caller of the function gave with it.
pub type ChartVisitor = unsafe extern "C" fn(context: *mut c_void, chart: *mut RRDSET);

/// The alerts of one host.
pub struct Engine {
    host: entry::Host,
}

unsafe extern "C" {
    pub fn nd_health_log(severity: Severity, text: Bytes);

    /// Makes what the alerts of a rule are made from.
    pub fn nd_health_config_new(definition: *const Definition) -> *mut RRD_ALERT_CONFIG;

    /// May be called on any thread, and under the lock of an engine.
    pub fn nd_health_config_free(config: *mut RRD_ALERT_CONFIG);

    /// Stores a rule in the database, under its hash.
    pub fn nd_health_store(definition: *const Definition);

    /// Sends a rule that is stored to Cloud, unless an alert of it was raised before: then Cloud has it.
    pub fn nd_health_tell_cloud(hash: *const [u8; 16]);

    /// Adds an alert to the configuration page. If somebody has changed it there, this calls `netdata_health_configure` with
    /// the change.
    pub fn nd_health_list(name: Bytes, source: Bytes, author: Author, is_on: bool);

    /// Adds the place where people make new alerts, and calls `netdata_health_configure` for each one that they have made.
    pub fn nd_health_list_place();

    /// Takes an alert, or without a name that place, from the page.
    pub fn nd_health_unlist(name: Bytes);

    /// Shows an alert as on or off.
    pub fn nd_health_show(name: Bytes, is_on: bool);

    /// On all hosts: deletes the alerts with this name, and makes those of the rules in use.
    pub fn nd_health_renew(name: Bytes);

    /// Writes to the trace of a test which file is read now.
    #[cfg_attr(
        not(feature = "agent-tests"),
        expect(dead_code, reason = "only a test has a trace")
    )]
    pub fn nd_health_trace_file(path: Bytes);

    /// Writes to the trace of a test what is wrong with a file.
    #[cfg_attr(
        not(feature = "agent-tests"),
        expect(dead_code, reason = "only a test has a trace")
    )]
    pub fn nd_health_trace_problem(text: Bytes);

    /// Writes a rule to the trace of a test: the text that its hash is computed from, or `why` it is not used. `line` is 0 for
    /// one of the dashboard.
    #[cfg_attr(
        not(feature = "agent-tests"),
        expect(dead_code, reason = "only a test has a trace")
    )]
    pub fn nd_health_trace_definition(
        definition: *const Definition,
        line: usize,
        hashed: Bytes,
        why: Bytes,
    );

    pub fn nd_health_clock() -> i64;

    /// Returns false once a pass has to end: the Agent stops, or the host is not collected any more.
    pub fn nd_health_goes_on(host: *mut RRDHOST) -> bool;

    /// Whether the host cannot go away while this thread works on it. If it can, only the lock of its engine keeps it.
    pub fn nd_health_host_stays(host: *mut RRDHOST) -> bool;

    /// Calls the visitor once.
    pub fn nd_health_host_name(host: *mut RRDHOST, visit: TextVisitor, context: *mut c_void);

    pub fn nd_health_host_labels(host: *mut RRDHOST, visit: LabelVisitor, context: *mut c_void);

    pub fn nd_health_chart_labels(chart: *mut RRDSET, visit: LabelVisitor, context: *mut c_void);

    /// How many labels, with their values, both charts have.
    pub fn nd_health_common_labels(a: *mut RRDSET, b: *mut RRDSET) -> usize;

    /// Calls the visitor once.
    pub fn nd_health_chart_texts(
        chart: *mut RRDSET,
        visit: ChartTextsVisitor,
        context: *mut c_void,
    );

    pub fn nd_health_chart_state(chart: *mut RRDSET) -> ChartState;

    /// Writes the times of the first and of the last sample in the database.
    pub fn nd_health_chart_stored(chart: *mut RRDSET, first: *mut i64, last: *mut i64);

    /// Writes a number of the first dimension with this id or name. Returns false, and writes nothing, if there is none.
    pub fn nd_health_dimension(
        chart: *mut RRDSET,
        name: Bytes,
        reading: Reading,
        value: *mut f64,
    ) -> bool;

    /// Writes the value of a variable that a collector has set for a chart. Returns false, and writes nothing, if there is
    /// none.
    pub fn nd_health_chart_variable(chart: *mut RRDSET, name: Bytes, value: *mut f64) -> bool;

    /// The same for a variable of the host.
    pub fn nd_health_host_variable(host: *mut RRDHOST, name: Bytes, value: *mut f64) -> bool;

    /// Visits the chart with this id, if it is collected, and then the charts of the context with this name, which ends with
    /// a NUL.
    pub fn nd_health_charts_of(
        host: *mut RRDHOST,
        name: *const c_char,
        visit: ChartVisitor,
        context: *mut c_void,
    );

    /// Runs the `lookup` of an alert. `scratch` is what `netdata_health_pass` got.
    pub fn nd_health_query(alert: *mut RRDCALC, chart: *mut RRDSET, scratch: *mut c_void)
    -> Answer;

    /// Looks for an alert in the log and in the database, which may take long.
    pub fn nd_health_find(
        host: *mut RRDHOST,
        chart: *mut RRDSET,
        config: *mut RRD_ALERT_CONFIG,
    ) -> Known;

    /// Makes the `RRDCALC` of an alert and links it to its chart. `known` is what `nd_health_find` said.
    pub fn nd_health_make(
        host: *mut RRDHOST,
        chart: *mut RRDSET,
        config: *mut RRD_ALERT_CONFIG,
        known: Known,
    ) -> Made;

    /// Unlinks an alert and frees it, as soon as nobody reads it any more.
    pub fn nd_health_unmake(host: *mut RRDHOST, alert: *mut RRDCALC);

    /// Sets the summary and the info of an alert.
    pub fn nd_health_set_texts(alert: *mut RRDCALC, summary: Bytes, info: Bytes);

    /// Shows the alert as it is now. `event` is its event since the last call, or null.
    pub fn nd_health_publish(
        host: *mut RRDHOST,
        alert: *mut RRDCALC,
        state: *const AlertState,
        event: *const Recorded,
    );

    /// Writes an event to the log. The alert is still linked to its chart.
    pub fn nd_health_record(
        host: *mut RRDHOST,
        alert: *mut RRDCALC,
        event: *const Event,
    ) -> Recorded;

    /// Keeps entries of the log until `nd_health_end_pass`, for the four functions below. Those of the repetitions of this pass
    /// come before them and are kept already.
    pub fn nd_health_keep(host: *mut RRDHOST, entries: *const u32, count: usize);

    /// Saves the events of this pass to the database.
    pub fn nd_health_save(host: *mut RRDHOST);

    /// The status in the last message that was sent for the alert of this entry, or a number that is no status. Entries are
    /// asked for in the order in which they are kept.
    pub fn nd_health_last_sent(host: *mut RRDHOST, entry: u32) -> i32;

    /// No message is sent for the entry. `reason` ends with a NUL.
    pub fn nd_health_not_sent(host: *mut RRDHOST, entry: u32, reason: *const c_char);

    pub fn nd_health_send(host: *mut RRDHOST, entry: u32, message: *const Message);

    /// Gives back the entries that were kept.
    pub fn nd_health_end_pass(host: *mut RRDHOST);

    /// Writes a name of an expression to the trace of a test. The texts end with a NUL. `value` and `chart` say nothing if
    /// `source` is null: the name stands for nothing.
    #[cfg_attr(
        not(feature = "agent-tests"),
        expect(dead_code, reason = "only a test has a trace")
    )]
    pub fn nd_health_trace_variable(
        alert: *mut RRDCALC,
        name: *const c_char,
        value: f64,
        source: *const c_char,
        chart: *mut RRDSET,
    );

    /// Writes the result of `calc`, `warn` or `crit` to the trace of a test. The texts end with a NUL. `error` is null if there
    /// is a value.
    #[cfg_attr(
        not(feature = "agent-tests"),
        expect(dead_code, reason = "only a test has a trace")
    )]
    pub fn nd_health_trace_expression(
        alert: *mut RRDCALC,
        part: *const c_char,
        value: f64,
        error: *const c_char,
    );
}

/// Reads the files, and makes the configuration page anew with the changes of the users. The alerts that exist stay: the caller
/// then detaches those of old rules and attaches the new ones, host by host.
///
/// # Safety
/// The arguments must follow the rules of this file. Only one thread calls this at a time.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_load(settings: *const Settings) {
    // SAFETY: the caller follows the rules above.
    unsafe { configuration::load(&*settings) }
}

/// There are no rules any more. The Agent ends.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_health_unload() {
    configuration::unload();
}

/// Does what the configuration page asks for. `alert` is empty for the place where people add alerts: then `added` is the name
/// of the new one, which is never empty for `ADD`. `is_saved`: the change comes from the disk, not from a person. Calls the visitor once, and returns the
/// status of the answer. After a success of `GET` and `TO_FILE` the text is what was asked for, else a message.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_configure(
    command: Command,
    alert: Bytes,
    added: Bytes,
    payload: Bytes,
    is_saved: bool,
    visit: TextVisitor,
    context: *mut c_void,
) -> u16 {
    // SAFETY: the caller follows the rules above.
    let (alert, added, payload) = unsafe { (alert.get(), added.get(), payload.get()) };
    let (status, text) = configuration::configure(command, alert, added, payload, is_saved);
    // SAFETY: the text lives until the end of the call; the caller gave the visitor what it expects.
    unsafe { visit(context, Bytes::of(&text)) };
    status
}

/// Whether an alert that is on has this name.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_is_taken(name: Bytes) -> Taken {
    // SAFETY: the caller follows the rules above.
    configuration::is_taken(unsafe { name.get() })
}

/// Visits each alert, with the texts of its first rule. The visitor must not call a function of this file.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_alerts(visit: AlertVisitor, context: *mut c_void) {
    configuration::each(|definition| {
        let [kind, component, class, recipient] = [
            &definition.kind,
            &definition.component,
            &definition.class,
            &definition.recipient,
        ]
        .map(|text| Bytes::of(text));
        // SAFETY: the texts live until the end of the call; the caller gave the visitor what it expects.
        unsafe { visit(context, kind, component, class, recipient) }
    });
}

/// For a test: visits each rule, in the order in which the names came first.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[cfg(feature = "agent-tests")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_test_rules(visit: RuleVisitor, context: *mut c_void) {
    // SAFETY: the definition lives until the end of the call; the caller gave the visitor what it expects.
    configuration::each_rule(|definition| unsafe { visit(context, definition) });
}

/// For a test: parses, prints and evaluates an expression, and calls the visitor once. `step` is a JSON object with its `text`,
/// `constants` and `values`.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[cfg(feature = "agent-tests")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_test_expression(
    step: Bytes,
    visit: PlayedVisitor,
    context: *mut c_void,
) {
    // SAFETY: the caller follows the rules above.
    let result = netdata_health_engine::check::play_expression(unsafe { step.get() });
    let nothing = Bytes::of(b"");
    let played = match &result {
        Err(at) => Played {
            is_expression: false,
            stopped_at: *at,
            source: nothing,
            printed: nothing,
            has_value: false,
            value: 0.0,
            log: nothing,
        },
        Ok(played) => Played {
            is_expression: true,
            stopped_at: 0,
            source: Bytes::of(&played.source),
            printed: Bytes::of(&played.printed),
            has_value: played.value.is_some(),
            value: played.value.unwrap_or_default(),
            log: Bytes::of(&played.log),
        },
    };
    // SAFETY: the texts live until the end of the call; the caller gave the visitor what it expects.
    unsafe { visit(context, &played) }
}

/// Says where the silencers are kept: what users silenced, or disabled, with the API. Nothing is, until they are loaded.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_set_silencers_file(path: Bytes) {
    // SAFETY: the caller follows the rules above.
    silencers::set_file(unsafe { path.get() });
}

#[unsafe(no_mangle)]
pub extern "C" fn netdata_health_load_silencers() {
    silencers::load();
}

/// Does what the query of a call of `/api/v1/manage/health` asks for, from the next pass on, and saves it. Calls the visitor
/// once with the answer, and returns whether that is JSON.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_manage(
    query: Bytes,
    visit: TextVisitor,
    context: *mut c_void,
) -> bool {
    // SAFETY: the caller follows the rules above.
    let answer = silencers::run(unsafe { query.get() });
    // SAFETY: the text lives until the end of the call; the caller gave the visitor what it expects.
    unsafe { visit(context, Bytes::of(&answer.text)) };
    answer.is_json
}

/// Whether nothing is to be sent for an alert of any kind.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_is_silenced(
    alert: Bytes,
    chart: Bytes,
    context: Bytes,
    host: Bytes,
) -> bool {
    // SAFETY: the caller follows the rules above.
    let subject = unsafe {
        Subject {
            alert: alert.get(),
            chart: chart.get(),
            context: context.get(),
            host: host.get(),
        }
    };
    silencers::in_use().silence(subject) != Silence::None
}

#[unsafe(no_mangle)]
pub extern "C" fn netdata_health_is_all_disabled() -> bool {
    silencers::in_use().disable_all()
}

/// For a test: calls the visitor once with what the file of the silencers would have.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[cfg(feature = "agent-tests")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_test_silencers(visit: TextVisitor, context: *mut c_void) {
    let text = silencers::in_use().to_json();
    // SAFETY: the text lives until the end of the call; the caller gave the visitor what it expects.
    unsafe { visit(context, Bytes::of(&text)) }
}

/// Makes the engine of a host. It has no alerts, and gets none before `netdata_health_open`.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_health_new() -> *mut Engine {
    Box::into_raw(Box::new(Engine {
        host: entry::Host::default(),
    }))
}

/// Frees an engine that has no alerts. It may be null.
///
/// # Safety
/// The engine is from `netdata_health_new`, and nobody uses it any more.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_free(engine: *mut Engine) {
    if !engine.is_null() {
        // SAFETY: the caller follows the rules above.
        drop(unsafe { Box::from_raw(engine) });
    }
}

/// From now on the charts of the host can get alerts.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_open(engine: *const Engine) {
    // SAFETY: the caller follows the rules above.
    unsafe { (*engine).host.open() }
}

/// Tells the engine of an entry of the log from before a restart, whose message is not decided. The oldest comes first.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_restore(
    engine: *const Engine,
    alert: u32,
    entry: u32,
    due: i64,
) {
    // SAFETY: the caller follows the rules above.
    unsafe { (*engine).host.restore(alert, entry, due) }
}

/// Makes the alerts that fit a chart and that it does not have. With a `name`, only those of that name.
///
/// # Safety
/// The arguments must follow the rules of this file. The caller holds a reference to the chart.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_attach(
    engine: *const Engine,
    host: *mut RRDHOST,
    chart: *mut RRDSET,
    name: Bytes,
) {
    // SAFETY: the caller follows the rules above.
    unsafe { (*engine).host.attach(host, chart, name.get()) }
}

/// Removes the alerts of a chart. After it, the engine does not use the chart any more.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_detach_chart(
    engine: *const Engine,
    host: *mut RRDHOST,
    chart: *mut RRDSET,
) {
    // SAFETY: the caller follows the rules above.
    unsafe { (*engine).host.detach_chart(host, chart) }
}

/// Removes the alerts with a name.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_detach_name(
    engine: *const Engine,
    host: *mut RRDHOST,
    name: Bytes,
) {
    // SAFETY: the caller follows the rules above.
    unsafe { (*engine).host.detach_name(host, name.get()) }
}

/// Removes all alerts. With `close`, the messages that wait are dropped too, and the host gets no new alerts until
/// `netdata_health_open`.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_detach_all(
    engine: *const Engine,
    host: *mut RRDHOST,
    close: bool,
) {
    // SAFETY: the caller follows the rules above.
    unsafe { (*engine).host.detach_all(host, close) }
}

/// Evaluates the alerts that are due, saves their events and sends the messages that are due. `scratch` is passed on to
/// `nd_health_query`.
///
/// # Safety
/// The arguments must follow the rules of this file. The host cannot go away during the call. Only one thread runs passes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_pass(
    engine: *const Engine,
    host: *mut RRDHOST,
    now: i64,
    scratch: *mut c_void,
) -> Outcome {
    // SAFETY: the caller follows the rules above.
    unsafe { (*engine).host.pass(host, now, scratch) }
}

/// Tells what a name would stand for in the expressions of a new alert of a chart: calls the visitor once, or never if the name
/// stands for nothing. No lock is held during its call. `engine` is null for a host that never had alerts.
///
/// # Safety
/// The arguments must follow the rules of this file. The caller holds a reference to the chart.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_explain(
    engine: *const Engine,
    host: *mut RRDHOST,
    chart: *mut RRDSET,
    name: Bytes,
    visit: MeaningVisitor,
    context: *mut c_void,
) {
    // SAFETY: the caller follows the rules above.
    let explained = unsafe {
        match engine.as_ref() {
            Some(engine) => engine.host.explain(host, chart, name.get()),
            None => entry::Host::default().explain(host, chart, name.get()),
        }
    };
    if let Some(explained) = explained {
        let meaning = Meaning {
            value: explained.resolved.value,
            source: Bytes::of(explained.resolved.source.as_bytes()),
            chart: Bytes::of(&explained.chart.id),
            context: Bytes::of(&explained.chart.context),
            candidates: explained.candidates,
        };
        // SAFETY: the texts live until the end of the call; the caller gave the visitor what it expects.
        unsafe { visit(context, &meaning) }
    }
}
