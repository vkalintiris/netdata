// SPDX-License-Identifier: GPL-3.0-or-later
//! What the alert rules in Rust and the Agent's C code call of each other. `build.rs` makes `netdata-alerts.h` from
//! `src/interface.rs`, with all of its comments. The C side is `src/health/alert-rules.c`.
//!
//! The rules for both sides:
//! - A function that is named `netdata_alerts_*` is written in Rust and called by C, one that is named `nd_alerts_*` the other
//!   way round.
//! - There is one engine for all nodes, with one lock. Rust holds it when it calls `nd_alerts_*`, so these MUST NOT call
//!   `netdata_alerts_*`, and who calls `netdata_alerts_*` MUST NOT hold a lock of the Agent.
//! - Those that are for the threads that show alerts never wait for a run, and may be called with any lock: `netdata_alerts_visit`
//!   and `netdata_alerts_counts` read a copy of what the last run left, `netdata_alerts_log`, `netdata_alerts_log_one` and
//!   `netdata_alerts_definition` read the database.
//! - `netdata_alerts_configure` never waits for a run either. `nd_alerts_list` calls it, by way of the dynamic configuration, and
//!   is the only function that may do so.
//! - Every pointer is valid for the call that receives it and never null, unless its comment says more. A text is UTF-8 without
//!   a terminator. The pointer of `Bytes` may be null when the length is 0.
//! - `_ms` is milliseconds. A time is counted from 1970.
//! - A panic never reaches C. The rules stop then, until the files are loaded again.
use crate::{
    config, entry,
    log::{self, To},
    prometheus::Endpoint,
    readers,
};
use netdata_promql::Settings;
use std::ffi::c_void;
use uuid::Uuid;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Bytes {
    pub data: *const u8,
    pub len: usize,
}

impl Bytes {
    pub(crate) fn of(value: &str) -> Self {
        Self::of_bytes(value.as_bytes())
    }

    pub(crate) fn of_bytes(value: &[u8]) -> Self {
        Self {
            data: value.as_ptr(),
            len: value.len(),
        }
    }

    /// # Safety
    /// The bytes must be valid.
    pub(crate) unsafe fn text(self) -> String {
        // SAFETY: the caller promises it.
        String::from_utf8_lossy(unsafe { self.bytes() }).into_owned()
    }

    /// # Safety
    /// The bytes must be valid as long as they are used.
    pub(crate) unsafe fn bytes<'a>(self) -> &'a [u8] {
        if self.len == 0 {
            return &[];
        }
        // SAFETY: the pointer may be null only when the length is 0; the caller has the rest.
        unsafe { std::slice::from_raw_parts(self.data, self.len) }
    }
}

#[repr(C)]
pub struct Options {
    /// The directory with the rule files of the user.
    pub user: Bytes,
    /// That of the package. Empty when its rules are not wanted.
    pub stock: Bytes,
    /// How long the log of transitions is kept.
    pub retention_ms: i64,
    /// The number of the first alert, when there was none before.
    pub first_number: u32,
    /// Who gets the messages of a rule without `notify`.
    pub default_recipient: Bytes,
}

/// A node, when the rules run.
#[repr(C)]
pub struct Node {
    pub guid: Bytes,
    pub name: Bytes,
    /// Alerts are not switched off for it. Says nothing about a node that is offline.
    pub has_health: bool,
    /// Its alerts are evaluated now: it is online, and its data is complete.
    pub runs: bool,
    pub is_online: bool,
    pub online_since_ms: i64,
    /// Netdata Cloud knows it, and gets its alerts.
    pub is_in_cloud: bool,
}

/// What `nd_alerts_is_taken` found.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
#[expect(dead_code, reason = "C makes these values")]
pub enum Taken {
    No,
    Yes,
    /// The files of `health.d` are being read again.
    Unknown,
}

/// What `nd_alerts_chart` found.
#[repr(C)]
#[derive(Default)]
pub struct Chart {
    /// False when there is no such chart in memory, and then the rest says nothing.
    pub exists: bool,
    pub is_obsolete: bool,
    pub every_ms: i64,
    /// When it was last collected.
    pub last_ms: i64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum Level {
    Clear,
    Warning,
    Critical,
}

/// Why the level of an alert changed.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum Reason {
    /// The value, or for how long it was so.
    Value,
    NoData,
    /// The rule or an override is another one now, or is gone.
    RuleChanged,
    /// The rule has more alerts than its group allows.
    Limit,
    /// What it watched was taken away.
    Removed,
}

/// What an alert is about, as it is shown.
#[repr(C)]
pub struct About {
    pub name: Bytes,
    /// The GUID of the node.
    pub node: Bytes,
    pub context: Bytes,
    /// A chart or a text that no chart has. Empty when all charts of the context on the node are meant.
    pub chart: Bytes,
    pub chart_name: Bytes,
    pub unit: Bytes,
    /// Both can be empty.
    pub summary: Bytes,
    pub info: Bytes,
    /// Who is told. Empty for the default.
    pub recipient: Bytes,
    pub class: Bytes,
    pub component: Bytes,
    pub r#type: Bytes,
}

/// The level of an alert changed.
#[repr(C)]
pub struct Transition {
    pub about: About,
    pub uuid: [u8; 16],
    /// The number of the alert, which no other one of this kind has.
    pub alert: u32,
    /// 1 for the first transition of the alert.
    pub number: u32,
    pub time_ms: i64,
    pub from: Level,
    pub to: Level,
    pub reason: Reason,
    /// NaN when there is none.
    pub value: f64,
    /// The one at the change before, or NaN.
    pub old_value: f64,
    /// For how long the alert had the old level, 0 when it is new.
    pub duration_ms: i64,
    /// For how long it has been raised, or was.
    pub raised_for_ms: i64,
}

/// A message for people.
#[repr(C)]
pub struct Letter {
    /// `from` and `old_value` are those of the message before, not of the change before. `recipient` is never empty.
    pub transition: Transition,
    /// As in `Alert`.
    pub source: Bytes,
    /// The file of the rule, below `alerts.d`, and the line in it. Empty when a person made it on the dashboard.
    pub file: Bytes,
    pub line: usize,
    /// The query of the rule.
    pub expression: Bytes,
    pub labels: Bytes,
    /// The other raised alerts of the node: how many, and `name=time` of each.
    pub warnings: usize,
    pub criticals: usize,
    pub other_warnings: Bytes,
    pub other_criticals: Bytes,
}

/// An alert as the last run left it.
#[repr(C)]
pub struct Alert {
    pub about: About,
    pub number: u32,
    /// The summary before the labels and the value were put into it, which is the same for all alerts of a rule.
    pub summary_text: Bytes,
    pub level: Level,
    /// The last one that there was, or NaN.
    pub value: f64,
    pub value_ms: i64,
    /// There is no new value.
    pub lacks_data: bool,
    /// The last transition: its two names, its time and the value then, or NaN.
    pub transition_uuid: [u8; 16],
    pub transition_id: i64,
    pub changed_ms: i64,
    pub changed_value: f64,
    /// What the rule says about it.
    pub definition: [u8; 16],
    /// Where the rule is: `line=…,file=…`, or another text.
    pub source: Bytes,
}

/// Gets each alert. It is valid for the call.
pub type AlertVisitor = unsafe extern "C" fn(context: *mut c_void, alert: *const Alert);

/// The alerts of a node.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Counts {
    pub clear: u32,
    pub warning: u32,
    pub critical: u32,
    /// Another number when there are other alerts, or their rules say something else.
    pub alerts_hash: u32,
    /// Another number after each transition.
    pub transitions_hash: u32,
}

/// A transition in the log.
#[repr(C)]
pub struct Logged {
    pub transition: Transition,
    /// Grows with each transition; usually its time in microseconds.
    pub id: i64,
    pub definition: [u8; 16],
    /// When the script that sent the message ended, or 0, and its exit code.
    pub sent_ms: i64,
    pub exit_code: i32,
}

/// Gets each transition. It is valid for the call.
pub type LogVisitor = unsafe extern "C" fn(context: *mut c_void, transition: *const Logged);

/// What a rule says about an alert, or said.
#[repr(C)]
pub struct Definition {
    pub uuid: [u8; 16],
    pub name: Bytes,
    pub context: Bytes,
    pub expression: Bytes,
    pub unit: Bytes,
    pub every_ms: i64,
    /// When the two levels begin and end. Empty for a level that the alert does not have.
    pub warning: Bytes,
    pub critical: Bytes,
    pub recipient: Bytes,
    /// Before the labels were put into them, as the rest.
    pub summary: Bytes,
    pub info: Bytes,
    pub class: Bytes,
    pub component: Bytes,
    pub r#type: Bytes,
}

/// Gets the definition. It is valid for the call.
pub type DefinitionVisitor =
    unsafe extern "C" fn(context: *mut c_void, definition: *const Definition);

/// Gets a text, which is valid for the call.
pub type TextVisitor = unsafe extern "C" fn(context: *mut c_void, text: Bytes);

/// What a connection to the database is for.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum DbMode {
    /// Only to read, beside the one that writes.
    Read,
    Write,
    /// To write, also when there is no file yet.
    Create,
    /// Not `alerts.db`, but the database of the Agent with the tables of the alerts of `health.d`. All threads share it, so there
    /// MUST NOT be a transaction.
    Agent,
}

/// How something with the database `alerts.db` ended.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[expect(dead_code, reason = "C makes these values")]
pub enum DbResult {
    Done,
    /// There is no such file.
    Missing,
    /// The content is broken, and no repetition helps.
    Damaged,
    /// It may work later, for example when the disk has space again.
    Failed,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum CellKind {
    /// Also NULL, which is 0.
    Number,
    Text,
    Bytes,
    /// Only for a statement. NaN is NULL.
    Real,
}

/// A value of the database.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Cell {
    pub kind: CellKind,
    /// The text or the bytes.
    pub text: Bytes,
    pub number: i64,
    pub real: f64,
}

/// How many cells a row of an answer has. Those that the statement does not have are NULL.
pub const MOST_COLUMNS: usize = 16;

/// The alerts of `alerts.d` have numbers above this one, and those of `health.d` below.
pub const FIRST_ALARM: u32 = 0x8000_0000;

/// Gets each row of an answer. The cells are valid for the call.
pub type RowVisitor = unsafe extern "C" fn(context: *mut c_void, row: *const Cell);

/// The `RRDCALC_STATUS` that the tables of the alerts of `health.d` have.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CloudStatus {
    Removed = -2,
    Clear = 1,
    Warning = 3,
    Critical = 4,
}

/// A transition in the tables of the alerts of `health.d`.
#[repr(C)]
pub struct CloudEntry {
    pub node: Bytes,
    /// `health_log_id` and `unique_id`.
    pub row: i64,
    pub number: i64,
    pub uuid: [u8; 16],
    pub from: CloudStatus,
    pub to: CloudStatus,
    /// Cloud has it already, but the texts are new.
    pub is_again: bool,
}

/// Where an alert comes from, for the dynamic configuration.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum Listing {
    /// Not an alert, but the place where they are, and where a new one can be added.
    All,
    /// A file of the package.
    Stock,
    /// A file of the user.
    User,
    /// A file, but a person changed the alert on the dashboard.
    Dashboard,
}

/// What a person wants of an alert on the dashboard, see `netdata_alerts_configure`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
#[expect(dead_code, reason = "C makes these values")]
pub enum Command {
    /// Answers with the JSON of the form.
    Schema,
    /// Answers with the JSON of the values.
    Get,
    /// Takes the values.
    Change,
    /// The same, but nobody is there who could correct them: they were stored earlier.
    Restore,
    /// Back to the file. An alert that is in no file is gone.
    Remove,
    Enable,
    Disable,
    /// Whether the alert is on, as the answer to a change says it.
    State,
    /// Answers with the YAML of the values, for a file.
    ToFile,
}

unsafe extern "C" {
    /// Whether an alert of `health.d` with this name is switched on. Both would be one alert on the dashboard and in Cloud.
    pub fn nd_alerts_is_taken(name: Bytes) -> Taken;

    /// Tells the dynamic configuration of an alert, and `source`, the place of the rule. `id` is the last part of its id there.
    pub fn nd_alerts_list(id: Bytes, source: Bytes, listing: Listing);

    /// Whether the dynamic configuration has the alert. It forgets one that a person removes only after that is answered.
    pub fn nd_alerts_is_listed(id: Bytes) -> bool;

    /// The alert is in no file any more.
    pub fn nd_alerts_unlist(id: Bytes);

    pub fn nd_alerts_chart(node: Bytes, chart: Bytes) -> Chart;

    /// Something in the rules is wrong; a line for the log.
    pub fn nd_alerts_problem(text: Bytes);

    pub fn nd_alerts_changed(transition: *const Transition);

    /// Whether people do not want to hear of it now.
    pub fn nd_alerts_is_silenced(transition: *const Transition) -> bool;

    /// Starts the script that sends the message. Null when that fails.
    pub fn nd_alerts_send(letter: *const Letter) -> *mut c_void;

    /// The exit code of the script, or -1 while it runs. After an exit code, `sent` is gone. With `give_up` it ends now.
    pub fn nd_alerts_letter_result(sent: *mut c_void, give_up: bool) -> i32;

    /// Opens `alerts.db`. When that is done, `db` is a connection for one thread at a time, else it is null.
    pub fn nd_alerts_db_open(mode: DbMode, db: *mut *mut c_void) -> DbResult;

    /// Runs one statement for each of the `rows` groups of `columns` cells, or once without any.
    pub fn nd_alerts_db_run(
        db: *mut c_void,
        sql: Bytes,
        cells: *const Cell,
        columns: usize,
        rows: usize,
        visit: RowVisitor,
        context: *mut c_void,
    ) -> DbResult;

    /// Takes back what is not committed.
    pub fn nd_alerts_db_close(db: *mut c_void);

    /// Gives the file another name, so that the next open makes a new one.
    pub fn nd_alerts_db_set_aside();

    /// Puts an entry of the tables on the way to Cloud.
    pub fn nd_alerts_tell_cloud(entry: *const CloudEntry);

    /// Whether what left the queue of this node was sent. While Cloud has not asked for the alerts, or a snapshot of them is due,
    /// the queue is emptied without that.
    pub fn nd_alerts_is_cloud_listening(node: Bytes) -> bool;

    /// The info of a transition as Cloud and the dashboard show it: with the reason, when that is not the value.
    pub fn nd_alerts_info_of_transition(
        transition: *const Transition,
        write: TextVisitor,
        context: *mut c_void,
    );

    /// The same for an alert as it is now: with the time since when there is no data.
    pub fn nd_alerts_info_of_alert(alert: *const Alert, write: TextVisitor, context: *mut c_void);
}

/// Reads the rule files, at the start and whenever they changed. The rules go on with their alerts, at the start with those in the
/// database.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_alerts_load(options: *const Options, settings: *const Settings) {
    // SAFETY: the caller follows the rules above.
    unsafe { entry::load(&*options, *settings) }
}

/// Evaluates the rules that are due. Returns the time at which the next one is, or the largest value when there is none.
///
/// The first node is the Agent's own. `stop` is set by another thread to end the run; what it found is then not used.
///
/// # Safety
/// - The arguments must follow the rules of this file.
/// - The hosts and the storage engine are initialised, and neither is torn down before the call returns.
/// - The caller may wait for the lock of the hosts and for SQLite.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_alerts_run(
    time_ms: i64,
    nodes: *const Node,
    count: usize,
    stop: *const bool,
) -> i64 {
    // SAFETY: the caller follows the rules above.
    unsafe { entry::run(time_ms, std::slice::from_raw_parts(nodes, count), stop) }
}

/// Does what a person wants of an alert, by the last part of its id in the dynamic configuration. Returns a status of that, and
/// gives `write` the answer: what the command says, or a message. `id`: empty for the schema of a new alert. `json`: the values,
/// for the commands that need some. A change is used from the next run, which should come soon.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_alerts_configure(
    command: Command,
    id: Bytes,
    json: Bytes,
    write: TextVisitor,
    context: *mut c_void,
) -> u16 {
    // SAFETY: the caller follows the rules above.
    let (id, json) = unsafe { (id.text(), json.text()) };
    let change = |is_new| config::Command::Change {
        json: &json,
        is_new,
    };
    let command = match command {
        Command::Schema => config::Command::Schema,
        Command::Get => config::Command::Get,
        Command::Change => change(true),
        Command::Restore => change(false),
        Command::Remove => config::Command::Remove,
        Command::Enable => config::Command::Enable,
        Command::Disable => config::Command::Disable,
        Command::State => config::Command::State,
        Command::ToFile => config::Command::ToFile(&json),
    };
    let (status, answer) = entry::configure(&id, &command);
    // SAFETY: as above.
    unsafe { write(context, Bytes::of(&answer)) };
    status
}

/// Tells what a change of an alert would have done in the last days. As `netdata_alerts_configure`, but nothing is changed. Can take
/// some seconds.
///
/// # Safety
/// As for `netdata_alerts_run`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_alerts_try(
    id: Bytes,
    json: Bytes,
    time_ms: i64,
    nodes: *const Node,
    count: usize,
    stop: *const bool,
    settings: *const Settings,
    write: TextVisitor,
    context: *mut c_void,
) -> u16 {
    // SAFETY: the caller follows the rules above.
    let (status, answer) = unsafe {
        let nodes = std::slice::from_raw_parts(nodes, count);
        entry::try_out(&id.text(), &json.text(), time_ms, nodes, stop, *settings)
    };
    // SAFETY: as above.
    unsafe { write(context, Bytes::of(&answer)) };
    status
}

/// The rules did not run for some time, because the computer slept. That time does not count for them.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_alerts_after_outage(time_ms: i64) {
    entry::after_outage(time_ms);
}

/// Shows the alerts of a node.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_alerts_visit(
    node: Bytes,
    visit: AlertVisitor,
    context: *mut c_void,
) {
    // SAFETY: the caller follows the rules above.
    unsafe { readers::visit(&node.text(), visit, context) }
}

/// # Safety
/// The argument must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_alerts_counts(node: Bytes) -> Counts {
    // SAFETY: the caller follows the rules above.
    readers::counts(&unsafe { node.text() })
}

/// The answer to `/api/v1/rules` or `/api/v1/alerts`, as Prometheus gives it: the HTTP status, and to `write` the JSON.
/// `node`: empty for the alerts of all nodes. `query`: the parameters as in the URL.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_alerts_respond(
    wants_rules: bool,
    node: Bytes,
    query: Bytes,
    write: TextVisitor,
    context: *mut c_void,
) -> u16 {
    let endpoint = match wants_rules {
        true => Endpoint::Rules,
        false => Endpoint::Alerts,
    };
    // SAFETY: the caller follows the rules above.
    let (node, query) = unsafe { (node.text(), query.text()) };
    let node = (!node.is_empty()).then_some(&*node);
    let (status, body) = readers::respond(&endpoint, node, &query);
    // SAFETY: as above.
    unsafe { write(context, Bytes::of(&body)) };
    status
}

/// Shows the transitions of a time, the newest first. Not those that only say that an alert is there now.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_alerts_log(
    after_ms: i64,
    before_ms: i64,
    visit: LogVisitor,
    context: *mut c_void,
) {
    // SAFETY: the caller follows the rules above.
    unsafe { log::between(after_ms, before_ms, To { visit, context }) }
}

/// Shows the transition with this UUID of 16 bytes, if there is one.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_alerts_log_one(
    uuid: *const u8,
    visit: LogVisitor,
    context: *mut c_void,
) {
    // SAFETY: the caller follows the rules above.
    unsafe { log::one(read_uuid(uuid), To { visit, context }) }
}

/// Shows the definition with this UUID of 16 bytes, if there is one.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_alerts_definition(
    uuid: *const u8,
    visit: DefinitionVisitor,
    context: *mut c_void,
) {
    // SAFETY: the caller follows the rules above.
    unsafe { log::definition(read_uuid(uuid), To { visit, context }) }
}

/// # Safety
/// There must be 16 bytes.
unsafe fn read_uuid(bytes: *const u8) -> Uuid {
    // SAFETY: the caller promises it.
    Uuid::from_bytes(unsafe { bytes.cast::<[u8; 16]>().read() })
}

/// Stores and frees everything, at the end of the Agent.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_alerts_stop(time_ms: i64) {
    entry::stop(time_ms);
}
