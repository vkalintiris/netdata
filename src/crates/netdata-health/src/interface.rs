// SPDX-License-Identifier: GPL-3.0-or-later
//! What the alert engine in Rust and the Agent's C code call of each other. `build.rs` makes `netdata-health-engine.h` from
//! `src/interface.rs`, with all of its comments. The C side is in `src/health`: `health.c`, `health-rust.c`,
//! `health-configuration.c`, `health_log.c` and `health-cloud.c`.
//!
//! The rules for both sides:
//! - A function that is named `netdata_health_*` is written in Rust and called by C, one that is named `nd_health_*` the other
//!   way round.
//! - Rust has the rules: it reads the files, and C passes on what people do on the configuration page.
//! - Each host has an engine with its own lock. Who calls `netdata_health_*` MUST NOT hold a lock that a `nd_health_*` takes,
//!   but that of the charts. The lock of the configuration is held while C visits what is in it, and not during another call.
//!   One thread at a time saves events and definitions: it holds a lock during `nd_health_sql` and `nd_health_is_in_cloud`.
//!   Who tells Cloud of a node, or changes many alerts of `alerts.d` in the tables, holds a lock during most functions that are
//!   about Cloud or the database, and the second one also during `nd_health_pin`. So nobody waits for that lock with one that
//!   `nd_health_pin` takes.
//! - What is known of a host besides its alerts, from `netdata_health_switch_host` to `netdata_health_settings_of`, is asked and told under
//!   any lock: these functions call nobody and wait for nobody.
//! - Rust has the log, and the scripts of the messages.
//! - Who reads alerts gets a list of them. It never waits for an engine, and no lock is held then: who reads may take any lock and as
//!   much time as it needs. An alert or its chart may be gone meanwhile.
//! - Every pointer is valid for the call that receives it and never null, unless its comment says more. A text has no NUL
//!   inside. The pointer of `Bytes` may be null when the length is 0.
//! - A chart that has alerts stays valid while the engine is locked. Before it leaves the index of its host, C calls
//!   `netdata_health_chart_leaves`, and after that `netdata_health_end_left`. Neither waits for an evaluation.
//! - Who calls a function with a host keeps that host until the function is back.
//! - A status is a number of [`Status`]; one from the database can be any number. Times are seconds since 1970, 0 for never.
//! - A panic stops the Agent, with a stack trace in its log: an engine that lost count of its alerts would use freed charts. No
//!   function here lets a panic out, as `extern "C"` functions of Rust never do.
use crate::answers::history;
use crate::life::Changes;
use crate::log::NodeLog;
use crate::others::Which;
use crate::{
    answers, cloud, configuration, entry, log, messages, others, page, round, settings, shown,
    silencers,
};
use netdata_health_engine::answers as written;
use netdata_health_engine::cloud::read_id;
use netdata_health_engine::definition::uuid;
use netdata_health_engine::engine;
use netdata_health_engine::pattern::Pattern;
use std::ffi::{CStr, c_char, c_void};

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
    DICTIONARY_ITEM = struct dictionary_item;
}

/// What the health thread is busy with.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum Job {
    /// It goes over the hosts,
    Hosts,
    /// and prepares one.
    Host,
    /// It looks up data.
    #[expect(dead_code, reason = "C says it")]
    Query,
    Evaluation,
    /// It writes an event to the logs of the Agent.
    Entry,
    /// It cleans the log of a host.
    Log,
    /// It passes events on to Cloud.
    Queue,
    NewCharts,
}

/// Whether the health thread waits, or a test plays its scenario instead.
#[cfg(feature = "agent-tests")]
#[repr(C)]
pub enum Scenario {
    /// There is none.
    #[expect(dead_code, reason = "C says it")]
    None,
    /// It was played until the time.
    #[expect(dead_code, reason = "C says it")]
    Goes,
    #[expect(dead_code, reason = "C says it")]
    Ended,
}

/// Why rules are to look at a chart again.
#[repr(C)]
pub struct ChartChanges {
    /// It is new, or changed in some way.
    pub is_new: bool,
    /// Its labels or its name changed: its alerts are made anew.
    pub is_relabeled: bool,
}

/// Text without a terminator.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Bytes {
    pub data: *const u8,
    pub len: usize,
}

impl Bytes {
    #[must_use]
    pub const fn of(value: &[u8]) -> Self {
        Self {
            data: value.as_ptr(),
            len: value.len(),
        }
    }

    /// # Safety
    /// The bytes must stay valid and unchanged for `'a`.
    #[must_use]
    pub unsafe fn get<'a>(self) -> &'a [u8] {
        if self.len == 0 {
            return &[];
        }
        // SAFETY: the pointer may be null only when the length is 0; the caller has the rest.
        unsafe { std::slice::from_raw_parts(self.data, self.len) }
    }
}

/// What `netdata.conf` says about alerts, of both kinds. Whether there are any is not here, see `netdata_health_is_on`.
#[repr(C)]
pub struct Settings {
    /// The rules of the package are used too.
    pub is_stock_used: bool,
    /// A pattern for the names of the alerts of `health.d` that are used.
    pub enabled_alerts: Bytes,
    /// For the rules that name none.
    pub script: Bytes,
    pub recipient: Bytes,
    pub repeat_warning: u32,
    pub repeat_critical: u32,
    /// The subject of a message is the summary of its alert, not the name.
    pub is_summary_used: bool,
    /// The seconds after which a script is stopped, 0 for no limit.
    pub script_time_limit: i32,
    /// The seconds from the start of a round over the nodes to that of the next one, at most.
    pub round_every: i32,
    /// The seconds without alerts after the computer has slept.
    pub pause_after_sleep: i32,
    /// How long the database keeps an event, in seconds, and how many of them `/api/v1/alarm_log` gives.
    pub log_retention: u32,
    pub log_entries: u32,
}

/// A rule of a file or of the dashboard, for the trace of a test. A text that is not given is empty.
#[cfg(feature = "agent-tests")]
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
    pub calculation: Bytes,
    pub warning: Bytes,
    pub critical: Bytes,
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

/// Which alerts.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum Kind {
    HealthD,
    /// Only in a build with PromQL.
    AlertsD,
}

/// Who wrote a rule.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Author {
    Stock,
    User,
    /// Somebody on the dashboard.
    Dashboard,
}

/// What the configuration page asks for, as `DYNCFG_CMDS`.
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

/// What the text of an answer to the configuration page is.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Form {
    /// For a person.
    Message,
    Json,
    Text,
    Yaml,
}

/// An answer to the configuration page, without its text.
#[repr(C)]
pub struct Answered {
    /// An HTTP status, or one of the dynamic configuration.
    pub status: u16,
    pub form: Form,
}

/// Which log of the Agent.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum Journal {
    Daemon,
    /// Of who asks: the dashboard, Netdata Cloud.
    Access,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum Severity {
    Debug,
    Info,
    Notice,
    Warning,
    Error,
    Critical,
}

/// Rules compare these numbers, and the database has them.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
#[expect(dead_code, reason = "C says them")]
pub enum Status {
    Removed = -2,
    Undefined = -1,
    Uninitialized = 0,
    Clear = 1,
    /// No alert has it: in a question it stands for the two that follow.
    Raised = 2,
    Warning = 3,
    Critical = 4,
}

/// The alerts of `alerts.d` have numbers from this one on, and those of `health.d` stay below. Both are in the tables for Cloud.
pub const FIRST_OF_ALERTS_D: u32 = 0x8000_0000;

const _: () = assert!(FIRST_OF_ALERTS_D == netdata_health_engine::log::FIRST_OF_ALERTS_D);

/// How many alerts of a host have each status.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Counts {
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
#[derive(Default)]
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

/// What a node does now, for the alerts of `alerts.d`.
#[repr(C)]
pub struct NodeState {
    /// Valid as long as the host.
    pub guid: Bytes,
    /// It is the Agent itself.
    pub is_own: bool,
    pub is_online: bool,
    /// Says nothing about one that is not online.
    pub online_since: i64,
    /// Its contexts are complete: at the start they are read from the database.
    pub is_loaded: bool,
    /// Cloud has given it an id.
    pub has_cloud_id: bool,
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

/// The `lookup` of a rule. The texts end with a NUL.
#[repr(C)]
pub struct Lookup {
    /// A pattern, empty for all.
    pub dimensions: *const c_char,
    pub time_group: *const c_char,
    /// What the time group does with the samples, as the rule has it. If it is empty, `comparison` and `operand` say it.
    pub condition: *const c_char,
    pub comparison: *const c_char,
    pub operand: f64,
    pub after: i32,
    pub before: i32,
    /// With the bits of `RRDR_OPTIONS`.
    pub options: u64,
}

/// The answer to the `lookup` of a rule. A query that fails may leave the last answer in it.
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

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum CellKind {
    Null,
    Number,
    /// In a statement, a value that is not a number is NULL.
    Real,
    Text,
    Bytes,
}

/// A value of the database. What its kind does not say is 0 or empty, but a text or bytes from the database have the number that they
/// begin with, too.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Cell {
    pub kind: CellKind,
    pub number: i64,
    pub real: f64,
    /// Also bytes.
    pub text: Bytes,
}

/// How a statement ended.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SqlEnd {
    Done,
    /// The content of the file is broken, and no repetition helps.
    Damaged,
    /// It may work later, for example when the disk has space again.
    Failed,
}

/// No answer of the database has more.
#[expect(dead_code, reason = "C has the array")]
pub const MOST_COLUMNS: usize = 40;

/// Statements that are kept have numbers from 1 to below this.
pub const MOST_KEPT_STATEMENTS: usize = 16;

/// Who saves an event from outside a pass.
#[expect(dead_code, reason = "C makes the values")]
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum Saves {
    /// METASYNC.
    Later,
    /// This thread, at once.
    Now,
    /// Nobody: health or the Agent stops.
    Never,
}

/// Who has given an id to a host.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum IdOf {
    Database,
    Cloud,
}

/// Whether a host is kept.
#[expect(dead_code, reason = "C makes the values")]
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum Pin {
    Kept,
    /// Not now: somebody tries to remove it.
    Busy,
    Nowhere,
}

/// A host that is kept, with its engine.
#[repr(C)]
pub struct Pinned {
    pub host: *mut RRDHOST,
    pub engine: *const Engine,
}

/// A message to Cloud, by its name in Protocol Buffers.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum Outgoing {
    /// `AlarmLogEntry`.
    Event,
    /// `AlarmSnapshot`.
    Snapshot,
    /// `ProvideAlarmConfiguration`.
    Definition,
}

/// What became of a message to Cloud.
#[expect(dead_code, reason = "C makes the values")]
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum Delivery {
    Taken,
    /// Not now: there is no connection, or no space.
    Refused,
    /// It is too big for the server.
    Never,
}

/// What `aclk-state` says about the alerts of a node.
#[repr(C)]
#[derive(Default)]
pub struct CloudState {
    /// Cloud wants to hear of them.
    pub is_streaming: bool,
    /// How often it compared the sum of their versions.
    pub checks: u32,
    pub events: u32,
    pub snapshots: u32,
}

/// All that others see of an alert, but its texts.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct AlertState {
    pub status: i32,
    pub old_status: i32,
    /// With the bits of the engine's `Flags`.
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

/// A line of the log of the alerts, with its fields. An empty text is no field.
#[repr(C)]
pub struct Line {
    pub severity: Severity,
    pub text: Bytes,
    pub node: Bytes,
    pub alert: u32,
    pub transition: [u8; 16],
    pub name: Bytes,
    pub chart_name: Bytes,
    pub context: Bytes,
    pub class: Bytes,
    pub component: Bytes,
    pub r#type: Bytes,
    pub recipient: Bytes,
    pub units: Bytes,
    pub summary: Bytes,
    pub info: Bytes,
    pub old_status: Bytes,
    pub status: Bytes,
    pub old_value: f64,
    pub value: f64,
    /// Seconds with the old status.
    pub duration: i64,
    /// Else there are no fields for the rest.
    pub is_of_health_d: bool,
    pub only_of_health_d: OnlyOfHealthD,
}

#[repr(C)]
pub struct OnlyOfHealthD {
    pub number: u32,
    /// Counts the events of the alert.
    pub event: u32,
    /// The identity of the rule.
    pub hash: [u8; 16],
    pub exec: Bytes,
    pub exit_code: i32,
    /// When the message is due.
    pub due: i64,
}

impl Default for OnlyOfHealthD {
    fn default() -> Self {
        Self {
            number: 0,
            event: 0,
            hash: [0; 16],
            exec: Bytes::of(b""),
            exit_code: 0,
            due: 0,
        }
    }
}

/// An entry of the log, or a repetition, for a test.
#[cfg(feature = "agent-tests")]
#[repr(C)]
pub struct Entry {
    pub number: u32,
    pub alert: u32,
    /// Counts the events of the alert.
    pub event: u32,
    /// Microseconds since 1970.
    pub global_id: u64,
    pub transition: [u8; 16],
    /// The identity of the rule.
    pub hash: [u8; 16],
    pub name: Bytes,
    /// The id of the chart.
    pub chart: Bytes,
    pub when: i64,
    pub old_status: i32,
    pub status: i32,
    pub old_value: f64,
    pub value: f64,
    /// Seconds with the old status, and since the alert was raised.
    pub duration: i64,
    pub raised_for: i64,
    /// Seconds that the message waits, and when it is due.
    pub delay: i32,
    pub due: i64,
    /// The numbers of the entries before and after it of the same alert, 0 for none.
    pub replaces: u32,
    pub replaced_by: u32,
    /// The time of a repetition, for one.
    pub last_repeat: i64,
    /// See `flags` in `netdata_health_engine::log`.
    pub flags: u32,
    /// When the script was started, and how it ended.
    pub sent_at: i64,
    pub exit_code: i32,
    /// An entry from before a restart does not have what follows.
    pub chart_name: Bytes,
    pub context: Bytes,
    pub units: Bytes,
    pub summary: Bytes,
    pub info: Bytes,
    pub class: Bytes,
    pub component: Bytes,
    pub r#type: Bytes,
    pub exec: Bytes,
    pub recipient: Bytes,
    pub source: Bytes,
}

/// What others know an event by.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Recorded {
    pub global_id: u64,
    pub transition: [u8; 16],
}

/// An alert of `health.d` at one moment.
#[repr(C)]
pub struct Alert {
    pub name: Bytes,
    /// The name of its chart, or the id of one without a name. Empty in the list of a chart.
    pub chart: Bytes,
    pub units: Bytes,
    /// Every how many seconds it is evaluated.
    pub every: i32,
    pub status: i32,
    pub value: f64,
}

/// Alerts in the order in which they were made.
#[repr(C)]
pub struct Alerts {
    /// Null if there are none.
    pub all: *const Alert,
    pub count: usize,
    pub owner: *mut AlertsOwner,
}

/// All that others see of an alert, for a test.
#[cfg(feature = "agent-tests")]
#[repr(C)]
pub struct WholeAlert {
    pub number: u32,
    /// With the labels of the chart in them.
    pub summary: Bytes,
    pub info: Bytes,
    pub state: AlertState,
    /// Its last event.
    pub last: Recorded,
}

/// How many alerts a node has.
#[repr(C)]
#[derive(Default)]
pub struct NodeCounts {
    /// Those of `health.d`.
    pub all: usize,
    /// The same by their statuses.
    pub of_health_d: Counts,
    pub of_alerts_d: Counts,
}

/// How many alerts of a chart have each status.
#[repr(C)]
#[derive(Default)]
pub struct ChartCounts {
    pub clear: u16,
    pub warning: u16,
    pub critical: u16,
    pub other: u16,
}

/// They are other numbers when the alerts of a node have changed.
#[repr(C)]
#[derive(Default)]
pub struct Versions {
    /// An alert is made or deleted. It starts again when the host is archived.
    pub alerts: u64,
    /// An alert is made, is deleted, or changes its status.
    pub events: u64,
}

/// What each message says of the Agent and of a node. The texts are valid for the call of the visitor.
#[repr(C)]
pub struct Sender {
    pub registry_hostname: Bytes,
    pub machine_guid: Bytes,
    /// Of the Agent itself, and the directory of the user there.
    pub own_registry_hostname: Bytes,
    pub user_directory: Bytes,
}

/// Takes a sender. `context` is what the caller of the function gave with it.
pub type SenderVisitor = unsafe extern "C" fn(context: *mut c_void, sender: *const Sender);

/// What the messages to Cloud say of a node. The texts are valid for the call of the visitor.
#[repr(C)]
pub struct CloudNode {
    /// Cloud knows it.
    pub is_in_cloud: bool,
    /// Its contexts are still being read from the database.
    pub is_loading: bool,
    pub is_archived: bool,
    /// The id that it has there, empty without one.
    pub id: Bytes,
    /// Of the Agent, empty without one.
    pub claim: Bytes,
    pub name: Bytes,
    /// Its short name, and the seconds from UTC.
    pub timezone: Bytes,
    pub utc_offset: i32,
}

/// Takes a node. `context` is what the caller of the function gave with it.
pub type CloudNodeVisitor = unsafe extern "C" fn(context: *mut c_void, node: *const CloudNode);

/// A message, for the trace of a test.
#[cfg(feature = "agent-tests")]
#[repr(C)]
pub struct Message {
    pub entry: u32,
    pub name: Bytes,
    pub script: Bytes,
    pub recipient: Bytes,
    pub summary: Bytes,
    pub info: Bytes,
    pub expression: Bytes,
    pub details: Bytes,
    pub raised_for: u32,
    pub warning_count: u32,
    pub critical_count: u32,
    pub warnings: Bytes,
    pub criticals: Bytes,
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

/// Where the members of a JSON object begin that C has begun, and ends.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Place {
    /// How many objects and lists are open there.
    pub depth: usize,
    /// The object has members already.
    pub has_members: bool,
    /// Each member is in a line of its own.
    pub has_lines: bool,
}

/// Something that a user can filter the history by.
#[repr(C)]
pub struct Filter {
    pub id: Bytes,
    pub name: Bytes,
    /// Its place on the page of the dashboard.
    pub order: u32,
    /// The values that are wanted, between `,` and `|`. All if it is empty.
    pub pattern: Bytes,
}

/// What `/api/v3/alert_transitions` is asked. The times are in seconds, and belong to it.
#[repr(C)]
pub struct Question {
    pub after: i64,
    pub before: i64,
    /// Of contexts that are in both of these lists, and of alerts with these names, see `ListQuestion`.
    pub scope_contexts: Bytes,
    pub contexts: Bytes,
    pub alerts: Bytes,
    /// If it is not empty, only the transition with this id is wanted, and nothing above counts, nor the nodes.
    pub transition: Bytes,
    /// The ids of the nodes, 16 bytes each. The pointer may be null if there are none.
    pub nodes: *const [u8; 16],
    pub node_count: usize,
    pub status: Filter,
    pub class: Filter,
    pub r#type: Filter,
    pub component: Filter,
    pub recipient: Filter,
    pub node: Filter,
    pub alert_name: Filter,
    pub chart: Filter,
    pub chart_context: Filter,
    /// Transitions with this id and with smaller ones are only counted.
    pub anchor: u64,
    /// `nextCursor` of the page before the one that is wanted. Empty for the first one. What it says of the time counts, not `after`.
    pub cursor: Bytes,
    /// How many transitions the answer has at most.
    pub most: u32,
    /// For the transitions and rules that name none.
    pub default_script: Bytes,
    pub default_recipient: Bytes,
    pub is_mcp: bool,
    pub is_rfc3339: bool,
    pub has_long_names: bool,
    /// The answer has the rules too.
    pub has_definitions: bool,
    pub is_debug: bool,
}

/// Which statuses are wanted: all, unless one is named.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Statuses {
    pub uninitialized: bool,
    pub undefined: bool,
    pub clear: bool,
    /// A warning or worse.
    pub raised: bool,
    pub warning: bool,
    pub critical: bool,
}

/// What `/api/v3/alerts` is asked, and belongs to it. The lists have `,` or `|` between two patterns, and are empty for all.
#[repr(C)]
pub struct ListQuestion {
    /// The contexts, which have to be in both lists, for the alerts of `alerts.d`. The others are of charts that C chooses.
    pub scope_contexts: Bytes,
    pub contexts: Bytes,
    /// The names of the alerts.
    pub alerts: Bytes,
    /// If it is not empty, only the alert is wanted that the transition with this id is about.
    pub transition: Bytes,
    pub statuses: Statuses,
    /// The answer has the names of the alerts, each alert, and its last value.
    pub has_names: bool,
    pub has_alerts: bool,
    pub has_values: bool,
    pub is_mcp: bool,
    pub is_rfc3339: bool,
    pub has_long_names: bool,
    /// Each member of the answer is in a line of its own.
    pub has_lines: bool,
    /// How many rows a table of an assistant has at most, 0 for all.
    pub most: usize,
}

/// What became of the question for the history.
#[repr(C)]
#[derive(Clone, Copy)]
pub enum Page {
    Done,
    /// Nobody waits for the answer any more.
    Over,
    BadCursor,
}

/// What became of the question for a rule.
#[repr(C)]
#[derive(Clone, Copy)]
pub enum Found {
    Yes,
    No,
    /// The database does not answer.
    Failed,
}

/// Takes the name of a node and the id that Cloud has given it, of 16 bytes, all zeros if there is none. `context` is what the
/// caller of the function gave with it.
pub type NodeVisitor =
    unsafe extern "C" fn(context: *mut c_void, name: Bytes, cloud_id: *const [u8; 16]);

/// Takes the GUID of a node and the context of a chart, which is empty if nobody knows it. `context` is what the caller of the
/// function gave with it.
pub type FoundAlertVisitor =
    unsafe extern "C" fn(context: *mut c_void, node: Bytes, chart_context: Bytes);

/// Takes an alert, for a test. `context` is what the caller of the function gave with it.
#[cfg(feature = "agent-tests")]
pub type WholeAlertVisitor = unsafe extern "C" fn(context: *mut c_void, alert: *const WholeAlert);

/// Takes the name and the value of a label. `context` is what the caller of the function gave with it.
pub type LabelVisitor = unsafe extern "C" fn(context: *mut c_void, name: Bytes, value: Bytes);

/// Takes a text. `context` is what the caller of the function gave with it.
pub type TextVisitor = unsafe extern "C" fn(context: *mut c_void, text: Bytes);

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

/// Takes a row of the answer to a statement, and says whether it wants more. `context` is what the caller of the function gave
/// with it.
pub type RowVisitor =
    unsafe extern "C" fn(context: *mut c_void, cells: *const Cell, count: usize) -> bool;

/// Says whether nobody waits for the answer any more. `context` is what the caller of the function gave with it.
pub type IsOver = unsafe extern "C" fn(context: *mut c_void) -> bool;

/// Takes an entry of the log, for a test. `context` is what the caller of the function gave with it.
#[cfg(feature = "agent-tests")]
pub type EntryVisitor = unsafe extern "C" fn(context: *mut c_void, entry: *const Entry);

/// Takes the meaning of a name. `context` is what the caller of the function gave with it.
pub type MeaningVisitor = unsafe extern "C" fn(context: *mut c_void, meaning: *const Meaning);

/// Takes a chart, which is valid for the call. `context` is what the caller of the function gave with it.
pub type ChartVisitor = unsafe extern "C" fn(context: *mut c_void, chart: *mut RRDSET);

/// Takes a chart, which is valid for the call, and says whether it wants more. `context` is what the caller of the function gave
/// with it.
pub type ChartStep = unsafe extern "C" fn(context: *mut c_void, chart: *mut RRDSET) -> bool;

/// Takes a host, which is kept for the call, with its engine. `scratch` is for `nd_health_query`, and null outside a round.
/// `context` is what the caller of the function gave with it.
pub type HostVisitor = unsafe extern "C" fn(
    context: *mut c_void,
    host: *mut RRDHOST,
    engine: *const Engine,
    scratch: *mut c_void,
);

/// The alerts of one host.
pub struct Engine {
    pub(crate) host: entry::Host,
}

/// A chart that has, or had, alerts. A pointer to it is one to `shown::Chart`.
pub struct Chart {
    _opaque: [u8; 0],
}

/// Keeps what `Alerts` points to.
pub struct AlertsOwner {
    _list: answers::charts::List,
}

/// The answer of `/api/v3/alerts` while C looks for the alerts. Only one thread uses it.
pub struct List {
    list: answers::list::List,
}

unsafe extern "C" {
    pub fn nd_health_log(journal: Journal, severity: Severity, text: Bytes);

    /// Adds an alert to the configuration page. If somebody has changed it there, this calls `netdata_health_configure` with
    /// the change.
    pub fn nd_health_list(kind: Kind, name: Bytes, source: Bytes, author: Author, is_on: bool);

    /// Adds the place where people make new alerts, and calls `netdata_health_configure` for each one that they have made.
    pub fn nd_health_list_place(kind: Kind);

    /// Whether the page has an alert. It forgets one that a person removes only after that is answered.
    pub fn nd_health_is_listed(kind: Kind, name: Bytes) -> bool;

    /// Takes an alert, or without a name that place, from the page.
    pub fn nd_health_unlist(kind: Kind, name: Bytes);

    /// Shows an alert as on or off.
    pub fn nd_health_show(kind: Kind, name: Bytes, is_on: bool);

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
    #[cfg(feature = "agent-tests")]
    pub fn nd_health_trace_definition(
        definition: *const Definition,
        line: usize,
        hashed: Bytes,
        why: Bytes,
    );

    pub fn nd_health_clock() -> i64;

    /// A clock in microseconds that nobody sets, and that stands still while the computer sleeps.
    pub fn nd_health_monotonic_us() -> u64;

    /// Returns false once the health thread has to end.
    pub fn nd_health_may_run() -> bool;

    /// Whether the health thread has to leave the computer to others, as when many hosts are connecting.
    pub fn nd_health_must_wait() -> bool;

    /// Waits a moment until it is asked again.
    pub fn nd_health_wait();

    /// The computer has slept. Before the hosts have their turns: this also tells `alerts.d`, and Cloud.
    pub fn nd_health_after_sleep();

    pub fn nd_health_busy(job: Job);
    pub fn nd_health_idle();

    /// Visits all hosts, until the health thread has to end. Looks after the scripts after each one.
    pub fn nd_health_round(visit: HostVisitor, context: *mut c_void);

    /// Visits all hosts, also while the Agent ends.
    pub fn nd_health_every_node(visit: HostVisitor, context: *mut c_void);

    /// Visits the hosts for which `netdata_health_is_in_use` is true.
    pub fn nd_health_hosts_in_use(visit: HostVisitor, context: *mut c_void);

    /// Visits the charts of a host. No lock is held during the calls.
    pub fn nd_health_charts(host: *mut RRDHOST, visit: ChartStep, context: *mut c_void);

    /// What changed in a chart since the last call.
    pub fn nd_health_take_changes(chart: *mut RRDSET) -> ChartChanges;

    /// Whether the host is collected now, and may have alerts.
    pub fn nd_health_is_online(host: *mut RRDHOST) -> bool;

    /// Calls the visitor once. Without a host it is the Agent itself.
    pub fn nd_health_cloud_node(host: *mut RRDHOST, visit: CloudNodeVisitor, context: *mut c_void);

    /// Whether Cloud knows the host.
    pub fn nd_health_is_in_cloud(host: *mut RRDHOST) -> bool;

    /// Whether Cloud can take messages about alerts.
    pub fn nd_health_is_cloud_online() -> bool;

    /// Copies a message and sends it.
    pub fn nd_health_send_to_cloud(what: Outgoing, message: Bytes) -> Delivery;

    /// Copies a message and gives it to `netdata_health_cloud_asks` on another thread within some seconds, as if Cloud had sent it. The
    /// name ends with a NUL and is never freed.
    pub fn nd_health_ask_later(name: *const c_char, message: Bytes);

    /// Visits the names of the options of a lookup, once.
    pub fn nd_health_lookup_options(options: i32, visit: TextVisitor, context: *mut c_void);

    /// The metadata thread calls `netdata_health_save_waiting` as soon as it can.
    pub fn nd_health_save_soon();

    /// Plays the scenario of a test until this time.
    #[cfg(feature = "agent-tests")]
    pub fn nd_health_play_until(time: i64) -> Scenario;

    /// Write to the trace of a test that a round begins, that the log of a host was read, and that a chart gets its alerts.
    #[cfg(feature = "agent-tests")]
    pub fn nd_health_trace_pass(now: i64, has_slept: bool);
    /// Gives other threads the time to do something, in a test with threads.
    #[cfg(feature = "agent-tests")]
    pub fn nd_health_trace_pause();
    #[cfg(feature = "agent-tests")]
    pub fn nd_health_trace_loaded(host: *mut RRDHOST);
    #[cfg(feature = "agent-tests")]
    pub fn nd_health_trace_changed(chart: *mut RRDSET, is_relabeled: bool);

    /// Returns false once a pass has to end: the Agent stops, or the host is not collected any more.
    pub fn nd_health_goes_on(host: *mut RRDHOST) -> bool;

    /// Calls the visitor once. Without a host it is the Agent itself.
    pub fn nd_health_host_name(host: *mut RRDHOST, visit: TextVisitor, context: *mut c_void);

    /// Calls the visitor once if there is a node with this GUID.
    pub fn nd_health_node(guid: Bytes, visit: NodeVisitor, context: *mut c_void);

    pub fn nd_health_node_state(host: *mut RRDHOST) -> NodeState;

    /// Returns false if there is no node with this GUID, or it has no chart with this id in memory.
    pub fn nd_health_chart(guid: Bytes, id: Bytes, state: *mut ChartState) -> bool;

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

    /// Runs the `lookup` of a rule. `scratch` is what the visitor of `nd_health_round` got. `answer` is an empty one. The number of
    /// the alert is for the trace of a test.
    pub fn nd_health_query(
        alert: u32,
        lookup: *const Lookup,
        chart: *mut RRDSET,
        scratch: *mut c_void,
        answer: *mut Answer,
    );

    /// Returns false if the chart has left the index of the host, or if the host was disconnected meanwhile. Its charts are then
    /// looked at again when it is back.
    pub fn nd_health_gets_alerts(host: *mut RRDHOST, chart: *mut RRDSET) -> bool;

    /// Gives back the reference that `netdata_health_chart_leaves` got.
    pub fn nd_health_let_go_of_chart(host: *mut RRDHOST, chart: *const DICTIONARY_ITEM);

    /// Gives the text as the name of a label may be, which can be empty.
    pub fn nd_health_clean_label(text: Bytes, visit: TextVisitor, context: *mut c_void);

    /// Calls the visitor once.
    pub fn nd_health_chart_units(chart: *mut RRDSET, visit: TextVisitor, context: *mut c_void);

    /// What `nd_health_set_shown_chart` got, null before.
    #[expect(improper_ctypes, reason = "C only passes it on")]
    pub fn nd_health_shown_chart(chart: *mut RRDSET) -> *const Chart;

    /// The chart keeps this for those who read its alerts, until `netdata_health_chart_goes`.
    #[expect(improper_ctypes, reason = "C only passes it on")]
    pub fn nd_health_set_shown_chart(chart: *mut RRDSET, shown: *const Chart);

    /// The clock in microseconds.
    pub fn nd_health_clock_us() -> u64;

    /// The Agent ends: an alert that goes now is not gone.
    pub fn nd_health_agent_ends() -> bool;

    /// Writes an event to the Agent's log of the alerts.
    pub fn nd_health_log_event(line: *const Line);

    #[cfg(feature = "agent-tests")]
    pub fn nd_health_trace_entry(entry: *const Entry);

    /// Runs a statement, and gives each row of the answer to the visitor until it returns false. If it does not work, that is in
    /// the Agent's log, unless the database is closed already.
    ///
    /// `connection`: null for the alerts of `health.d`, whose tables are in the database of the Agent. Those of `alerts.d` say which
    /// one, and use it on one thread at a time.
    ///
    /// The health thread prepares a statement with a number above 0 once: the number always stands for the same text, and for
    /// `connection` null.
    ///
    /// `is_over` can be null. Else it is asked from time to time while the statement runs, and ends it, which is no failure.
    ///
    /// `place` can be null. Else the number is 0, and the prepared statement stays there for the next call with the same text, on
    /// the same thread. There is null before the first one. In the end the caller gives it to `nd_health_end_sql`.
    pub fn nd_health_sql(
        connection: *mut c_void,
        statement: Bytes,
        number: usize,
        place: *mut *mut c_void,
        values: *const Cell,
        count: usize,
        visit: RowVisitor,
        is_over: Option<unsafe extern "C" fn(context: *mut c_void) -> bool>,
        context: *mut c_void,
    ) -> SqlEnd;

    /// Frees what `nd_health_sql` left at a place. It can be null.
    pub fn nd_health_end_sql(prepared: *mut c_void);

    pub fn nd_health_saves() -> Saves;

    /// Keeps the host with this id until `nd_health_unpin`, on the same thread, and writes it to `pinned`.
    #[expect(improper_ctypes, reason = "C only passes it on")]
    pub fn nd_health_pin(id: *const [u8; 16], whose: IdOf, pinned: *mut Pinned) -> Pin;
    pub fn nd_health_unpin(host: *mut RRDHOST);

    /// What the messages about a host say of it and of the Agent. Without a host it is the Agent itself.
    pub fn nd_health_sender(host: *mut RRDHOST, visit: SenderVisitor, context: *mut c_void);

    /// Writes to the trace of a test what became of a message. The text ends with a NUL.
    #[cfg_attr(
        not(feature = "agent-tests"),
        expect(dead_code, reason = "only a test has a trace")
    )]
    pub fn nd_health_trace_notification(entry: u32, outcome: *const c_char);

    #[cfg(feature = "agent-tests")]
    pub fn nd_health_trace_message(message: *const Message);

    /// Writes to the trace of a test what the database said about the last message before an entry.
    #[cfg_attr(
        not(feature = "agent-tests"),
        expect(dead_code, reason = "only a test has a trace")
    )]
    pub fn nd_health_trace_last_sent(entry: u32, has_failed: bool, is_found: bool, status: i32);

    /// Writes a name of an expression to the trace of a test. The texts end with a NUL. `value` and `chart` say nothing if
    /// `source` is null: the name stands for nothing.
    #[cfg_attr(
        not(feature = "agent-tests"),
        expect(dead_code, reason = "only a test has a trace")
    )]
    pub fn nd_health_trace_variable(
        alert: u32,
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
        alert: u32,
        part: *const c_char,
        value: f64,
        error: *const c_char,
    );
}

/// Keeps a copy of what was read from `netdata.conf`. Only the first call counts.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_set_settings(read: *const Settings) {
    // SAFETY: the caller follows the rules above.
    unsafe { settings::set(&*read) }
}

/// The settings, valid as long as the Agent runs: the defaults, without a script and a recipient, until they are read. Each text
/// ends with a NUL, which its length does not count.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_health_settings() -> *const Settings {
    settings::get()
}

/// Whether the Agent has alerts. It has, unless `netdata.conf` says no.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_health_is_on() -> bool {
    settings::is_on()
}

#[unsafe(no_mangle)]
pub extern "C" fn netdata_health_switch(is_on: bool) {
    settings::switch(is_on);
}

/// Reads the files in the `health.d` of the user and in that of the package, which is empty if its alerts are not wanted. Makes the
/// configuration page anew with the changes of the users. The alerts that exist stay until `netdata_health_make_anew`.
///
/// # Safety
/// The arguments must follow the rules of this file. Only one thread calls this at a time.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_load(user_directory: Bytes, stock_directory: Bytes) {
    // SAFETY: the caller follows the rules above.
    unsafe { configuration::load(user_directory.get(), stock_directory.get()) }
}

/// Makes the alerts of all hosts anew, from the rules in use.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_health_make_anew() {
    round::make_all_anew();
}

/// Evaluates the alerts of all hosts, again and again until the Agent ends. The health thread calls it, which is registered as a
/// worker.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_health_run() {
    round::run();
}

/// There are no rules any more, of both kinds. The Agent ends.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_health_unload() {
    if let Some(others) = others::get() {
        others.stop();
    }
    configuration::unload();
}

/// Sends what is new about the alerts of all nodes to Cloud, which is online. One thread at a time calls this, each second. It holds
/// no lock and may wait for the database.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_health_tell_cloud() {
    cloud::tell_all();
}

/// Does what a message of Cloud about alerts asks for. Returns false if it cannot be read. The name is the one that it has in Protocol
/// Buffers, and ends with a NUL. The caller holds no lock and may wait for the database.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_cloud_asks(name: *const c_char, message: Bytes) -> bool {
    // SAFETY: the caller follows the rules above.
    unsafe { cloud::take(CStr::from_ptr(name), message.get()) }
}

/// `engine` is null for a host of a test.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_cloud_state(engine: *const Engine) -> CloudState {
    // SAFETY: the caller follows the rules above.
    let engine = unsafe { engine.as_ref() };
    engine.map_or_else(CloudState::default, |engine| engine.host.cloud.shown())
}

/// The sum of the versions of the alerts that Cloud has of a host, from the database. `engine` is null for a host of a test.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_cloud_version(engine: *const Engine) -> u64 {
    // SAFETY: the caller follows the rules above.
    let engine = unsafe { engine.as_ref() };
    engine.map_or(0, |engine| cloud::version(&engine.host))
}

/// Does what the configuration page asks for. `alert` is empty for the place where people add alerts: then `added` is the name
/// of the new one, which is never empty for `ADD`. `source`: who asks, in words. `is_saved`: the change comes from the disk, not
/// from a person. Calls the visitor once.
///
/// # Safety
/// The arguments must follow the rules of this file. For `TEST`, the hosts and the storage engine are there until the call returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_configure(
    kind: Kind,
    command: Command,
    alert: Bytes,
    added: Bytes,
    payload: Bytes,
    source: Bytes,
    is_saved: bool,
    visit: TextVisitor,
    context: *mut c_void,
) -> Answered {
    // SAFETY: the caller follows the rules above.
    let request = unsafe {
        page::Request {
            command,
            alert: alert.get(),
            added: added.get(),
            payload: payload.get(),
            source: source.get(),
            is_saved,
        }
    };
    let page::Answer { status, form, text } = page::answer(kind, &request);
    // SAFETY: the text lives until the end of the call; the caller gave the visitor what it expects.
    unsafe { visit(context, Bytes::of(&text)) };
    Answered { status, form }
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

/// Makes the engine of a host, which has this id in the database. It has no alerts, and gets none before `netdata_health_open`.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_new(node: *const [u8; 16]) -> *mut Engine {
    // SAFETY: the caller follows the rules above.
    let host = entry::Host::new(NodeLog::new(unsafe { *node }));
    Box::into_raw(Box::new(Engine { host }))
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

/// Says whether the host may have alerts. It may not before the first call. `engine` is null for a host of a test: here and in
/// the functions that follow, such a host has no alerts and takes no notes.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_switch_host(engine: *const Engine, is_on: bool) {
    // SAFETY: the caller follows the rules above.
    if let Some(engine) = unsafe { engine.as_ref() } {
        engine.host.life.switch(is_on);
    }
}

/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_is_host_on(engine: *const Engine) -> bool {
    // SAFETY: the caller follows the rules above.
    let engine = unsafe { engine.as_ref() };
    engine.is_some_and(|engine| engine.host.life.is_on())
}

/// Whether the host is on, and its log was read: then its charts have alerts.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_is_in_use(engine: *const Engine) -> bool {
    // SAFETY: the caller follows the rules above.
    let engine = unsafe { engine.as_ref() };
    engine.is_some_and(|engine| engine.host.life.is_in_use())
}

/// A chart of the host is new or has changed, which `nd_health_take_changes` says already.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_chart_changed(engine: *const Engine) {
    // SAFETY: the caller follows the rules above.
    if let Some(engine) = unsafe { engine.as_ref() } {
        engine.host.life.note(Changes::CHART);
    }
}

/// The labels of the host changed: in the next round all its alerts are made anew.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_host_relabeled(engine: *const Engine) {
    // SAFETY: the caller follows the rules above.
    if let Some(engine) = unsafe { engine.as_ref() } {
        engine.host.life.note(Changes::LABELS);
    }
}

/// Whether charts of the host wait for their alerts.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_has_changed_charts(engine: *const Engine) -> bool {
    // SAFETY: the caller follows the rules above.
    let engine = unsafe { engine.as_ref() };
    engine.is_some_and(|engine| engine.host.life.is_changed())
}

/// A child connects. The database keeps its events for `log_retention` seconds.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_connected(engine: *const Engine, log_retention: u32) {
    // SAFETY: the caller follows the rules above.
    if let Some(engine) = unsafe { engine.as_ref() } {
        engine.host.life.set_log_retention(log_retention);
    }
}

/// The host is not evaluated before this time.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_postpone(engine: *const Engine, until: i64) {
    // SAFETY: the caller follows the rules above.
    if let Some(engine) = unsafe { engine.as_ref() } {
        engine.host.life.postpone(until);
    }
}

/// Counts the rounds for `netdata_health_rounds_since` from now on. A round does it itself for a host that is online.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_see(engine: *const Engine) {
    // SAFETY: the caller follows the rules above.
    if let Some(engine) = unsafe { engine.as_ref() } {
        engine.host.life.see();
    }
}

/// How many rounds the health thread has made since it saw the host online. It makes them also when the Agent has no alerts.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_rounds_since(engine: *const Engine) -> u64 {
    // SAFETY: the caller follows the rules above.
    let engine = unsafe { engine.as_ref() };
    engine.map_or(0, |engine| engine.host.life.rounds_since_seen())
}

/// The settings as they count for a host: without texts and entries until its log is read.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_settings_of(engine: *const Engine) -> *const Settings {
    // SAFETY: the caller follows the rules above.
    let engine = unsafe { engine.as_ref() };
    settings::of(engine.is_some_and(|engine| engine.host.life.has_settings()))
}

/// Saves the definitions that the database does not have yet, and then the events of all hosts that come from outside a pass. Or
/// drops them, when the Agent ends. Returns how many events there were.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_health_save_waiting(is_dropped: bool) -> usize {
    log::save_waiting(is_dropped)
}

/// Calls `call` with a host and what Rust has of it: nothing, if it never had alerts.
///
/// # Safety
/// The arguments follow the rules of this file.
unsafe fn with_host<T>(
    engine: *const Engine,
    host: *mut RRDHOST,
    call: impl FnOnce(entry::Pinned<'_>) -> T,
) -> T {
    // SAFETY: the caller promises it.
    unsafe {
        match engine.as_ref() {
            Some(engine) => call(entry::Pinned::new(host, &engine.host)),
            None => call(entry::Pinned::new(host, &entry::Host::default())),
        }
    }
}

/// Gives the parts of `/api/v1/alarms` to the visitor, or those of `/api/v1/alarms_values`: the raised alerts of a host, or all.
/// `engine` is null for a host that never had alerts.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_alarms(
    engine: *const Engine,
    host: *mut RRDHOST,
    is_all: bool,
    has_only_values: bool,
    visit: TextVisitor,
    context: *mut c_void,
) {
    // SAFETY: the caller gave the visitor what it expects.
    let mut sink = |text: &[u8]| unsafe { visit(context, Bytes::of(text)) };
    // SAFETY: the caller follows the rules above.
    unsafe {
        with_host(engine, host, |node| {
            answers::alarms(node, is_all, has_only_values, &mut sink);
        });
    }
}

/// The number that `/api/v1/alarm_count` gives: how many alerts of a host have a status, or are raised. With `contexts`, which are words between `,`, `|` and spaces, only those of charts with one of them.
/// `engine` is null for a host that never had alerts.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_count_alarms(
    engine: *const Engine,
    status: Status,
    contexts: Bytes,
) -> usize {
    // SAFETY: the caller follows the rules above.
    let (engine, contexts) = unsafe { (engine.as_ref(), contexts.get()) };
    engine.map_or(0, |engine| {
        answers::count_alarms(&engine.host.alerts, status as i32, contexts)
    })
}

/// `UNKNOWN` for a number that is no status.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_health_status_name(status: i32) -> Bytes {
    Bytes::of(engine::Status::name_of(status).as_bytes())
}

/// Gives the parts of `/api/v1/alarm_log` to the visitor: the entries of a host after a number, only those of a chart if there is one.
/// Returns false if the database does not answer; what the visitor got is of no use then. `engine` is null for a host that never had
/// alerts.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_alarm_log(
    engine: *const Engine,
    host: *mut RRDHOST,
    after: i64,
    chart: Bytes,
    visit: TextVisitor,
    context: *mut c_void,
) -> bool {
    // SAFETY: the caller gave the visitor what it expects.
    let mut sink = |text: &[u8]| unsafe { visit(context, Bytes::of(text)) };
    // SAFETY: the caller follows the rules above.
    unsafe {
        with_host(engine, host, |node| {
            answers::alarm_log(node, after, chart.get(), &mut sink)
        })
    }
}

/// Gives the members of the answer of `/api/v3/alert_transitions` to the visitor, about alerts of both kinds. `is_over` is asked from
/// time to time, with `context_of_is_over`: if nobody waits for the answer any more, the visitor gets nothing.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_history(
    question: *const Question,
    is_over: IsOver,
    context_of_is_over: *mut c_void,
    place: Place,
    visit: TextVisitor,
    context: *mut c_void,
) -> Page {
    // SAFETY: the caller gave the visitor what it expects.
    let mut sink = |text: &[u8]| unsafe { visit(context, Bytes::of(text)) };
    // SAFETY: the caller follows the rules above.
    let Some(question) = (unsafe { (*question).read() }) else {
        return Page::BadCursor;
    };
    // SAFETY: the caller gave the function what it expects.
    let is_over = || unsafe { is_over(context_of_is_over) };
    match history::history(question, is_over, node_of, place.into(), &mut sink) {
        true => Page::Done,
        false => Page::Over,
    }
}

/// Gives the members of the answer of `/api/v3/alert_config` to the visitor: what the rule with this id says, of either kind.
/// Nothing if there is none. `recipient` is for one that names none.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_definition(
    id: Bytes,
    recipient: Bytes,
    place: Place,
    visit: TextVisitor,
    context: *mut c_void,
) -> Found {
    // SAFETY: the caller gave the visitor what it expects.
    let mut sink = |text: &[u8]| unsafe { visit(context, Bytes::of(text)) };
    // SAFETY: the caller follows the rules above.
    let (id, recipient) = unsafe { (id.get(), recipient.get()) };
    history::definition(id, recipient, place.into(), &mut sink)
}

/// Begins the answer of `/api/v3/alerts`, about alerts of both kinds. With a transition the visitor gets its node and its context,
/// and only these are for C to look at. Returns null if there is no such transition.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_list_new(
    question: *const ListQuestion,
    visit: FoundAlertVisitor,
    context: *mut c_void,
) -> *mut List {
    // SAFETY: the caller follows the rules above.
    let (question, transition) = unsafe { (&*question, (*question).transition.get()) };
    // SAFETY: as above.
    let (mut wanted, mut contexts) = unsafe {
        let contexts = [question.scope_contexts.get(), question.contexts.get()];
        (question.read(), contexts.map(Pattern::of_request))
    };
    if !transition.is_empty() {
        let is_found = read_id(transition).is_some_and(|id| {
            history::alert_of_transition(id, |node, chart_context, alert| {
                wanted.number = alert;
                if !chart_context.is_empty() {
                    contexts = [Pattern::of_request(chart_context), Pattern::default()];
                }
                let node = uuid(node);
                // SAFETY: the caller gave the visitor what it expects, and the texts are valid for the call.
                unsafe {
                    visit(
                        context,
                        Bytes::of(node.as_bytes()),
                        Bytes::of(chart_context),
                    )
                };
            })
        });
        if !is_found {
            return std::ptr::null_mut();
        }
    }
    let list = answers::list::List::new(wanted, contexts);
    Box::into_raw(Box::new(List { list }))
}

/// The next alerts are of this host, whose GUID is `node` and whose place in the answer is `number`. Returns whether its charts can
/// have an alert that is wanted: it is not worth a look at them otherwise. `engine` is null for a host that never had alerts.
///
/// # Safety
/// The arguments must follow the rules of this file. The list is from `netdata_health_list_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_list_node(
    list: *mut List,
    engine: *const Engine,
    host: *mut RRDHOST,
    number: usize,
) -> bool {
    // SAFETY: the caller follows the rules above.
    unsafe {
        let host_of = engine.as_ref().map(|engine| &engine.host);
        (*list).list.begin_node(host, host_of, number)
    }
}

/// Adds the alerts that a chart has. Returns whether one of them is wanted.
///
/// # Safety
/// The same. The caller holds a reference to the chart.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_list_chart(list: *mut List, chart: *mut RRDSET) -> bool {
    // SAFETY: the caller follows the rules above.
    unsafe {
        let shown = nd_health_shown_chart(chart).cast::<shown::Chart>();
        shown
            .as_ref()
            .is_some_and(|shown| (*list).list.add_chart(chart, shown))
    }
}

/// Adds the alerts of `alerts.d` that the node with this GUID has. Returns whether one of them is wanted.
///
/// # Safety
/// The same.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_list_others(
    list: *mut List,
    node: *const [u8; 16],
) -> bool {
    // SAFETY: the caller follows the rules above.
    unsafe { (*list).list.add_others(&*node) }
}

/// Gives the members of the answer to the visitor. The list is gone after it.
///
/// # Safety
/// The same.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_list_write(
    list: *mut List,
    place: Place,
    visit: TextVisitor,
    context: *mut c_void,
) {
    // SAFETY: the caller gave the visitor what it expects.
    let mut sink = |text: &[u8]| unsafe { visit(context, Bytes::of(text)) };
    // SAFETY: the caller follows the rules above.
    let list = unsafe { Box::from_raw(list) };
    list.list.write(place.into(), &mut sink);
}

/// For a list that is not written. It may be null.
///
/// # Safety
/// The same.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_list_free(list: *mut List) {
    if !list.is_null() {
        // SAFETY: the caller follows the rules above.
        drop(unsafe { Box::from_raw(list) });
    }
}

impl From<Place> for written::Place {
    fn from(place: Place) -> Self {
        Self {
            depth: place.depth,
            has_members: place.has_members,
            has_lines: place.has_lines,
        }
    }
}

impl Filter {
    /// # Safety
    /// The texts stay valid for `'a`.
    unsafe fn read<'a>(&self) -> written::history::Filter<'a> {
        // SAFETY: the caller promises it.
        unsafe {
            written::history::Filter {
                id: self.id.get(),
                name: self.name.get(),
                order: self.order,
                pattern: self.pattern.get(),
            }
        }
    }
}

impl Question {
    /// `None` if the cursor is none.
    ///
    /// # Safety
    /// It follows the rules of this file.
    unsafe fn read(&self) -> Option<history::Question<'_>> {
        // SAFETY: the caller promises it.
        let cursor = match unsafe { self.cursor.get() } {
            b"" => None,
            text => Some(written::history::Cursor::read(text)?),
        };
        // SAFETY: the caller promises it.
        let transition = unsafe { self.transition.get() };
        let which = if transition.is_empty() {
            let nodes = if self.node_count == 0 {
                &[]
            } else {
                // SAFETY: as above.
                unsafe { std::slice::from_raw_parts(self.nodes, self.node_count) }
            };
            Some(Which::Of {
                nodes: nodes.iter().copied().collect(),
                after: self.after,
                before: self.before,
            })
        } else {
            read_id(transition).map(Which::One)
        };
        if which.is_none() {
            entry::log(
                Severity::Error,
                &[b"HEALTH: Invalid transition given ", transition],
            );
        }
        // SAFETY: as above.
        let question = unsafe {
            history::Question {
                which,
                contexts: [self.scope_contexts.get(), self.contexts.get()].map(Pattern::of_request),
                alerts: Pattern::of_request(self.alerts.get()),
                filters: written::history::Filters {
                    status: self.status.read(),
                    class: self.class.read(),
                    kind: self.r#type.read(),
                    component: self.component.read(),
                    recipient: self.recipient.read(),
                    node: self.node.read(),
                    alert: self.alert_name.read(),
                    chart: self.chart.read(),
                    context: self.chart_context.read(),
                },
                anchor: self.anchor,
                cursor,
                most: self.most,
                script: self.default_script.get(),
                recipient: self.default_recipient.get(),
                form: written::Form {
                    is_mcp: self.is_mcp,
                    is_rfc3339: self.is_rfc3339,
                    has_long_names: self.has_long_names,
                    has_definitions: self.has_definitions,
                    is_debug: self.is_debug,
                },
            }
        };
        Some(question)
    }
}

impl ListQuestion {
    /// Without the transition.
    ///
    /// # Safety
    /// It follows the rules of this file.
    unsafe fn read(&self) -> written::list::Question {
        let Statuses {
            uninitialized,
            undefined,
            clear,
            raised,
            warning,
            critical,
        } = self.statuses;
        written::list::Question {
            // SAFETY: the caller promises it.
            names: Pattern::of_request(unsafe { self.alerts.get() }),
            statuses: written::list::Statuses {
                uninitialized,
                undefined,
                clear,
                raised,
                warning,
                critical,
            },
            number: 0,
            form: written::Form {
                is_mcp: self.is_mcp,
                is_rfc3339: self.is_rfc3339,
                has_long_names: self.has_long_names,
                ..written::Form::default()
            },
            has_names: self.has_names,
            has_alerts: self.has_alerts,
            has_values: self.has_values,
            has_lines: self.has_lines,
            most: self.most,
        }
    }
}

/// What C knows of the node with this GUID.
pub(crate) fn node_of(guid: &[u8]) -> Option<written::history::Node> {
    unsafe extern "C" fn take(context: *mut c_void, name: Bytes, cloud_id: *const [u8; 16]) {
        // SAFETY: the context is `node` below, and the rest is valid for the call.
        unsafe {
            *context.cast() = Some(written::history::Node {
                name: name.get().to_vec(),
                cloud_id: *cloud_id,
            });
        }
    }
    let mut node = None;
    // SAFETY: the text is valid for the call, and the visitor gets what it expects.
    unsafe { nd_health_node(Bytes::of(guid), take, (&raw mut node).cast()) };
    node
}

/// Deletes the entries of a host that are older than its retention. None if that is not known yet: `stream.conf` may keep those of
/// a child for longer than `netdata.conf` says.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_clean_log(engine: *const Engine, node: *const [u8; 16]) {
    // SAFETY: the caller follows the rules above.
    let (host, node) = unsafe { (&(*engine).host, &*node) };
    log::clean(node, &host.log, host.life.log_retention());
}

/// Deletes the alerts of the charts that the database does not have any more. Nothing else of the engine runs.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_health_end_deleted_charts() {
    log::end_deleted_charts();
}

/// The bytes that the logs of all hosts have in memory.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_health_log_memory() -> usize {
    netdata_health_engine::log::memory()
}

/// Looks after the scripts of messages. Returns after how many microseconds to call it again; to call it earlier does no harm.
/// Only the health thread may call it.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_health_tend_scripts() -> u64 {
    messages::tend().as_micros() as u64
}

/// For a test: whether who frees a chart waits for who uses it.
#[cfg(feature = "agent-tests")]
#[unsafe(no_mangle)]
pub extern "C" fn netdata_health_test_freeing() -> bool {
    shown::does_who_frees_wait()
}

/// For a test: calls `run` while the engine is locked, as during an evaluation.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[cfg(feature = "agent-tests")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_test_with_engine(
    engine: *const Engine,
    host: *mut RRDHOST,
    run: unsafe extern "C" fn(context: *mut c_void),
    context: *mut c_void,
) {
    // SAFETY: the caller follows the rules above.
    unsafe { (*engine).host.with_engine(host, |_| run(context)) }
}

/// Waits until all messages are sent, or the Agent ends. Only the health thread may call it.
#[cfg(feature = "agent-tests")]
#[unsafe(no_mangle)]
pub extern "C" fn netdata_health_wait_for_scripts() {
    messages::wait_for_all();
}

/// Whether the charts of the host can get alerts. `engine` is null for a host that never had alerts.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_is_open(engine: *const Engine) -> bool {
    // SAFETY: the caller follows the rules above.
    let engine = unsafe { engine.as_ref() };
    engine.is_some_and(|engine| engine.host.is_open())
}

/// For a test: visits the entries that are in memory, the newest first.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[cfg(feature = "agent-tests")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_test_log(
    engine: *const Engine,
    visit: EntryVisitor,
    context: *mut c_void,
) {
    // SAFETY: the caller follows the rules above.
    for entry in unsafe { (*engine).host.log.entries() } {
        // SAFETY: the entry lives until the end of the call; the caller gave the visitor what it expects.
        Entry::with(&entry, |entry| unsafe { visit(context, entry) });
    }
}

/// For a test: the alerts of a host. `engine` is null for one that never had any.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[cfg(feature = "agent-tests")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_test_alerts(
    engine: *const Engine,
    visit: WholeAlertVisitor,
    context: *mut c_void,
) {
    // SAFETY: the caller follows the rules above.
    let engine = unsafe { engine.as_ref() };
    let alerts = engine.map(|engine| engine.host.alerts.list());
    for alert in alerts.unwrap_or_default() {
        let now = alert.now();
        let whole = WholeAlert {
            number: alert.number,
            summary: Bytes::of(alert.summary(&now)),
            info: Bytes::of(alert.info(&now)),
            state: now.state,
            last: now.last,
        };
        // SAFETY: the caller gave the visitor what it expects.
        unsafe { visit(context, &whole) };
    }
}

/// For a test: how many alerts of `health.d` had each status in the last pass, 0 before the first one.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[cfg(feature = "agent-tests")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_test_counts(engine: *const Engine) -> Counts {
    // SAFETY: the caller follows the rules above.
    let engine = unsafe { engine.as_ref() };
    let counts = engine.and_then(|engine| engine.host.life.counts());
    counts.unwrap_or_default()
}

/// For a test: the next numbers of an entry and of an alert are at least `first` and below `first + count`.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[cfg(feature = "agent-tests")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_test_set_numbers(
    engine: *const Engine,
    first: u32,
    count: u32,
) {
    // SAFETY: the caller follows the rules above.
    unsafe { (*engine).host.log.set_numbers(first, count) }
}

/// For a test: gives a chart its alerts, as the health thread does.
///
/// # Safety
/// The arguments must follow the rules of this file. The caller holds a reference to the chart.
#[cfg(feature = "agent-tests")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_test_attach(
    engine: *const Engine,
    host: *mut RRDHOST,
    chart: *mut RRDSET,
) {
    // SAFETY: the caller follows the rules above.
    unsafe { (*engine).host.attach(host, chart, b"") }
}

/// For a test: deletes the alerts of a chart.
///
/// # Safety
/// The same.
#[cfg(feature = "agent-tests")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_test_detach(
    engine: *const Engine,
    host: *mut RRDHOST,
    chart: *mut RRDSET,
) {
    // SAFETY: the caller follows the rules above.
    unsafe { (*engine).host.detach_chart(host, chart) }
}

/// The chart is about to leave the index of its host: `nd_health_gets_alerts` says false for it already. `reference` keeps the chart
/// until its alerts are deleted, and is then given back. Once the chart has left, call `netdata_health_end_left`.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_chart_leaves(
    engine: *const Engine,
    chart: *mut RRDSET,
    reference: *const DICTIONARY_ITEM,
) {
    // SAFETY: the caller follows the rules above.
    unsafe { (*engine).host.leave(chart, reference) }
}

/// Deletes the alerts of the charts that have left the index. If somebody has the engine, it is left to them.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_end_left(engine: *const Engine, host: *mut RRDHOST) {
    // SAFETY: the caller follows the rules above.
    unsafe { (*engine).host.end_left(host) }
}

/// The chart is freed after this, which waits for walks that use it. It has no alerts: it has left the index, or the engine of its
/// host is closed. `shown` is what `nd_health_set_shown_chart` got.
///
/// # Safety
/// The arguments must follow the rules of this file. Nobody but walks uses the chart any more.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_chart_goes(shown: *const Chart) {
    // SAFETY: the caller follows the rules above.
    unsafe { entry::forget_chart(shown.cast()) }
}

/// Removes all alerts. With `close`, the messages that wait and the log in memory are dropped too, and the host gets no new
/// alerts until `netdata_health_open`.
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

impl Alerts {
    fn of(list: Option<answers::charts::List>) -> Self {
        let list = list.filter(|list| !list.alerts().is_empty());
        list.map_or(
            Self {
                all: std::ptr::null(),
                count: 0,
                owner: std::ptr::null_mut(),
            },
            |list| Self {
                all: list.alerts().as_ptr(),
                count: list.alerts().len(),
                owner: Box::into_raw(Box::new(AlertsOwner { _list: list })),
            },
        )
    }
}

/// The alerts of a chart, for `netdata_health_alerts_free`. `chart` is null for one that never had any.
///
/// # Safety
/// The arguments must follow the rules of this file. The caller holds a reference to the chart.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_alerts_of_chart(chart: *const Chart) -> Alerts {
    // SAFETY: the caller follows the rules above.
    let chart = unsafe { chart.cast::<shown::Chart>().as_ref() };
    Alerts::of(chart.map(answers::charts::List::of_chart))
}

/// The same for the alerts of a host whose charts are still there. `engine` is null for a host that never had alerts.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_alerts_of_host(engine: *const Engine) -> Alerts {
    // SAFETY: the caller follows the rules above.
    let engine = unsafe { engine.as_ref() };
    Alerts::of(engine.map(|engine| answers::charts::List::of_host(&engine.host.alerts)))
}

/// # Safety
/// The list is from one of the functions above, and nobody uses it any more.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_alerts_free(alerts: Alerts) {
    if !alerts.owner.is_null() {
        // SAFETY: the caller follows the rules above.
        drop(unsafe { Box::from_raw(alerts.owner) });
    }
}

/// Gives the member `alarms` of a chart in the version 1 to the visitor. `chart` is null for one that never had alerts.
///
/// # Safety
/// The arguments must follow the rules of this file. The caller holds a reference to the chart.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_chart_alarms(
    chart: *const Chart,
    place: Place,
    visit: TextVisitor,
    context: *mut c_void,
) {
    // SAFETY: the caller gave the visitor what it expects.
    let mut sink = |text: &[u8]| unsafe { visit(context, Bytes::of(text)) };
    // SAFETY: the caller follows the rules above.
    let chart = unsafe { chart.cast::<shown::Chart>().as_ref() };
    answers::charts::alarms(chart, place.into(), &mut sink);
}

/// The same for the member `alerts` in the details of a query, which a chart without alerts does not have.
///
/// # Safety
/// The same.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_chart_details(
    chart: *const Chart,
    has_long_names: bool,
    place: Place,
    visit: TextVisitor,
    context: *mut c_void,
) {
    // SAFETY: the caller gave the visitor what it expects.
    let mut sink = |text: &[u8]| unsafe { visit(context, Bytes::of(text)) };
    // SAFETY: the caller follows the rules above.
    if let Some(chart) = unsafe { chart.cast::<shown::Chart>().as_ref() } {
        answers::charts::details(chart, has_long_names, place.into(), &mut sink);
    }
}

/// The same for the member `alerts` in the variables of a chart: the alerts of its host whose values the rules of the chart can
/// use. `engine` is null for a host that never had alerts.
///
/// # Safety
/// The same.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_chart_variables(
    engine: *const Engine,
    chart: *mut RRDSET,
    place: Place,
    visit: TextVisitor,
    context: *mut c_void,
) {
    // SAFETY: the caller gave the visitor what it expects.
    let mut sink = |text: &[u8]| unsafe { visit(context, Bytes::of(text)) };
    // SAFETY: the caller follows the rules above.
    unsafe {
        let alerts = engine.as_ref().map(|engine| &engine.host.alerts);
        answers::charts::variables(alerts, chart, place.into(), &mut sink);
    }
}

/// `chart` is null for one that never had alerts.
///
/// # Safety
/// The arguments must follow the rules of this file. The caller holds a reference to the chart.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_chart_counts(chart: *const Chart) -> ChartCounts {
    // SAFETY: the caller follows the rules above.
    let chart = unsafe { chart.cast::<shown::Chart>().as_ref() };
    chart.map_or_else(ChartCounts::default, shown::Chart::counts)
}

/// How many alerts of both kinds the node with this GUID has. `engine` is null for a host that never had alerts.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_counts(
    engine: *const Engine,
    node: *const [u8; 16],
) -> NodeCounts {
    // SAFETY: the caller follows the rules above.
    let (engine, node) = unsafe { (engine.as_ref(), &*node) };
    answers::charts::counts(engine.map(|engine| &engine.host.alerts), node)
}

/// The same for numbers that change with the alerts. Who shows both asks for these first: with older ones the reader comes back
/// for the alerts, with newer ones it would not.
///
/// # Safety
/// The same.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_health_versions(
    engine: *const Engine,
    node: *const [u8; 16],
) -> Versions {
    // SAFETY: the caller follows the rules above.
    let (engine, node) = unsafe { (engine.as_ref(), &*node) };
    answers::charts::versions(engine.map(|engine| &engine.host.alerts), node)
}

/// The bytes that the alerts of all hosts have in memory, for those who read them.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_health_alert_memory() -> usize {
    shown::memory()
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
