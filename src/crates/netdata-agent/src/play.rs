// SPDX-License-Identifier: GPL-3.0-or-later
//! What a test has other parts of the Agent do: collectors, children that connect, METASYNC, Cloud, and who asks the API. The player of
//! the scenarios in `netdata-health` is made of it.
//!
//! These functions make and remove hosts and charts. Who keeps one with [`Host::lent`] or [`ChartRef::from_ptr`] promises there that it is
//! not used after its end.
use crate::sys::{Bytes, Poll, charts::RRDSET, hosts::RRDHOST, play as sys};
use crate::{ChartRef, Host, Reading};
use std::{
    ffi::{CStr, c_char, c_void},
    ptr::{self, NonNull},
};

pub use sys::{
    PLAY_CANNOT_SEND as CANNOT_SEND, PLAY_NOT_CONNECTED as NOT_CONNECTED,
    PLAY_TOO_LARGE as TOO_LARGE, PlayCharts as Charts,
};

fn or_null(text: Option<&CStr>) -> *const c_char {
    text.map_or(ptr::null(), CStr::as_ptr)
}

/// Calls `call` with a visitor of texts and its context, and returns the texts, one after the other.
fn text_of(call: impl FnOnce(sys::PlayTextVisitor, *mut c_void)) -> Vec<u8> {
    unsafe extern "C" fn add(context: *mut c_void, text: Bytes) {
        // SAFETY: the context is the vector below, which nobody else uses during the call, and the text is valid for it.
        unsafe { (*context.cast::<Vec<u8>>()).extend(text.get()) }
    }

    let mut all = Vec::new();
    call(add, (&raw mut all).cast());
    all
}

/// The same, or `None` when the call says that this build cannot do it.
fn text_if_built(call: impl FnOnce(sys::PlayTextVisitor, *mut c_void) -> bool) -> Option<Vec<u8>> {
    let mut is_built = false;
    let text = text_of(|visit, context| is_built = call(visit, context));
    is_built.then_some(text)
}

// The Agent.

/// Sets the time of day and the other clock, in microseconds. From the first call on, they only move when a test sets them, and by a
/// microsecond at each look.
pub fn set_clocks(time_of_day_us: u64, monotonic_us: u64) {
    // SAFETY: it has no conditions.
    unsafe { sys::test_clock_set(time_of_day_us, monotonic_us) }
}

/// Whether the monotonic clock goes on by itself.
pub fn let_clock_go(goes: bool) {
    // SAFETY: it has no conditions.
    unsafe { sys::test_clock_let_go(goes) }
}

/// How far the monotonic clock goes at each look, 1 at the start.
pub fn set_step_of_clock(step_us: u64) {
    // SAFETY: it has no conditions.
    unsafe { sys::test_clock_set_step(step_us) }
}

/// The Agent starts now, and keeps `history` samples of each dimension in memory. Before anything else of it is made.
pub fn begin(history: i32) {
    // SAFETY: it has no conditions.
    unsafe { sys::nd_agent_play_begin(history) }
}

/// Makes what the Agent has before health starts. The directories of the alerts are in `directory`.
pub fn prepare(directory: &CStr) {
    // SAFETY: the text is valid for the call.
    unsafe { sys::nd_agent_play_prepare(directory.as_ptr()) }
}

/// The end of [`prepare`].
pub fn finish() {
    // SAFETY: it has no conditions.
    unsafe { sys::nd_agent_play_finish() }
}

/// Reads the settings, the alerts and the silencers of health.
pub fn load_health() {
    // SAFETY: it has no conditions.
    unsafe { sys::health_plugin_init() }
}

/// Reads the alerts of both kinds again.
pub fn reload_alerts() {
    // SAFETY: it has no conditions.
    unsafe { sys::health_plugin_reload() }
}

/// Reads the alerts of `alerts.d`, and returns what is wrong with them. `None` in a build without them.
pub fn load_alerts_d() -> Option<Vec<u8>> {
    // SAFETY: the visitor gets its context.
    text_if_built(|visit, context| unsafe { sys::nd_agent_play_load_alerts_d(visit, context) })
}

/// The Agent is told to end: by a signal, or else by a command.
pub fn end(is_signal: bool) {
    // SAFETY: it has no conditions.
    unsafe { sys::nd_agent_play_end(is_signal) }
}

/// Ends the process at once, without a word to anybody.
pub fn crash() -> ! {
    // SAFETY: it has no conditions.
    unsafe { sys::nd_agent_play_crash() }
}

/// Gives free memory back to the system, and returns how many users the texts of the Agent have.
pub fn users_of_texts() -> usize {
    // SAFETY: it has no conditions.
    unsafe { sys::nd_agent_play_users_of_texts() }
}

/// Health has to wait for a long query, or not any more.
pub fn make_health_wait(waits: bool) {
    // SAFETY: they have no conditions.
    unsafe {
        if waits {
            sys::stream_control_backfill_query_started();
        } else {
            sys::stream_control_backfill_query_finished();
        }
    }
}

// The database.

/// Opens the files of the Agent's database in place of the one in memory. Returns whether that worked.
pub fn open_database() -> bool {
    // SAFETY: it has no conditions.
    unsafe { sys::nd_agent_play_open_database() }
}

/// SQLite takes the time of `unixepoch()` from the clock of the Agent. Returns whether that worked.
pub fn set_clock_of_database() -> bool {
    // SAFETY: it has no conditions.
    unsafe { sys::nd_agent_play_set_clock_of_database() }
}

/// Copies the Agent's database to a file. Returns whether that worked.
pub fn save_database(filename: &CStr) -> bool {
    // SAFETY: the text is valid for the call.
    unsafe { sys::nd_agent_play_copy_database(filename.as_ptr(), true) }
}

/// Fills the Agent's database from such a file. Returns whether that worked.
pub fn load_database(filename: &CStr) -> bool {
    // SAFETY: the text is valid for the call.
    unsafe { sys::nd_agent_play_copy_database(filename.as_ptr(), false) }
}

/// Runs statements in the Agent's database, or in a file. The error is that of SQLite.
pub fn run_sql(filename: Option<&CStr>, sql: &CStr) -> Result<(), Vec<u8>> {
    let error = text_of(|visit, context| {
        // SAFETY: the texts are valid for the call, and the visitor gets its context.
        unsafe { sys::nd_agent_play_sql(or_null(filename), sql.as_ptr(), visit, context) }
    });
    if error.is_empty() { Ok(()) } else { Err(error) }
}

/// Starts METASYNC.
pub fn start_metasync() {
    // SAFETY: it has no conditions.
    unsafe { sys::nd_agent_play_start_metasync() }
}

/// METASYNC saves what waits now. Returns when that is done.
pub fn run_metasync() {
    // SAFETY: it has no conditions.
    unsafe { sys::metadata_scan_for_scenario() }
}

/// Stops METASYNC, after it has saved what waits.
pub fn stop_metasync() {
    // SAFETY: it has no conditions.
    unsafe { sys::metadata_sync_shutdown() }
}

/// Calls `run` during a transaction of METASYNC that fails.
pub fn in_failed_transaction(mut run: impl FnMut()) {
    unsafe extern "C" fn call<F: FnMut()>(context: *mut c_void) {
        // SAFETY: the context is the function below, which nobody else uses during the call.
        unsafe { (*context.cast::<F>())() }
    }

    fn call_of<F: FnMut()>(_: &F) -> unsafe extern "C" fn(*mut c_void) {
        call::<F>
    }

    // SAFETY: the function gets its context, during the call.
    unsafe { sys::metadata_unittest_failed_transaction(call_of(&run), (&raw mut run).cast()) }
}

/// Loads the nodes that only the database knows.
pub fn load_archived_hosts() {
    // SAFETY: it has no conditions.
    unsafe { sys::nd_agent_play_load_archived_hosts() }
}

// Nodes.

/// A label for a host or a chart.
pub type Label<'a> = (&'a CStr, &'a CStr);

fn labels_for_c(labels: &[Label<'_>]) -> Vec<sys::PlayLabel> {
    let of = |&(name, value): &Label<'_>| sys::PlayLabel {
        name: name.as_ptr(),
        value: value.as_ptr(),
    };
    labels.iter().map(of).collect()
}

/// The connection of a child.
///
/// Invariant: C made it, and it goes back once, with `end` or for the next one.
pub struct Connection(NonNull<sys::RECEIVER>);

impl Connection {
    /// The child is gone.
    pub fn end(self) {
        // SAFETY: this value has the connection, and is gone after this.
        unsafe { sys::nd_agent_play_disconnect(self.0.as_ptr()) }
    }
}

/// Makes a virtual node, which counts as online without a connection.
pub fn virtual_node(name: &CStr, guid: &CStr) -> Option<NonNull<RRDHOST>> {
    // SAFETY: the texts are valid for the call.
    NonNull::new(unsafe { sys::nd_agent_play_virtual_node(name.as_ptr(), guid.as_ptr()) })
}

/// A child connects, with what `stream.conf` says about the API key `health-trace`: what its receiver does before the first line.
/// `before`: the connection that it has already, which ends. `is_refused`: the service thread is busy with the host, so there is no
/// connection.
///
/// `None` if the child was connected although it had to be refused, or the other way round.
pub fn connect(
    name: &CStr,
    guid: &CStr,
    before: Option<Connection>,
    is_refused: bool,
) -> Option<(NonNull<RRDHOST>, Option<Connection>)> {
    let before = before.map_or(ptr::null_mut(), |before| before.0.as_ptr());
    let mut connection = ptr::null_mut();
    // SAFETY: the texts are valid for the call, and the connection from before is not used again.
    let host = unsafe {
        let (name, guid) = (name.as_ptr(), guid.as_ptr());
        sys::nd_agent_play_connect(name, guid, before, is_refused, &mut connection)
    };
    NonNull::new(host).map(|host| (host, NonNull::new(connection).map(Connection)))
}

/// The host with this GUID, if there is one.
pub fn find_host(guid: &CStr) -> Option<NonNull<RRDHOST>> {
    // SAFETY: the text is valid for the call.
    NonNull::new(unsafe { sys::nd_agent_play_find_host(guid.as_ptr()) })
}

/// Functions for the tests.
impl Host {
    /// Removes a host that is offline, as `netdatacli remove-stale-node`. Returns false if somebody uses it.
    pub fn remove(self) -> bool {
        // SAFETY: the host is there, and this value of it is gone after this.
        unsafe { sys::nd_agent_play_remove_host(self.as_ptr()) }
    }

    /// The host keeps nothing but its history, as when it is offline for long.
    pub fn archive(&self) {
        // SAFETY: the host is kept.
        unsafe { sys::nd_agent_play_archive_host(self.as_ptr()) }
    }

    /// Whether a virtual node is online.
    pub fn set_online(&self, is_online: bool) {
        // SAFETY: the host is kept.
        unsafe { sys::nd_agent_play_set_online(self.as_ptr(), is_online) }
    }

    /// Whether the contexts of the host are loaded from the database. Else they are being loaded.
    pub fn set_loaded(&self, is_loaded: bool) {
        // SAFETY: the host is kept.
        unsafe { sys::nd_agent_play_set_loaded(self.as_ptr(), is_loaded) }
    }

    /// Where the host is: the name of its time zone, the short one, and the seconds to UTC.
    pub fn set_timezone(&self, name: &CStr, short: &CStr, offset: i32) {
        let (name, short) = (name.as_ptr(), short.as_ptr());
        // SAFETY: the host is kept, and the texts are valid for the call.
        unsafe { sys::nd_agent_play_set_timezone(self.as_ptr(), name, short, offset) }
    }

    /// The host has these labels, and no others of the kind.
    pub fn set_labels(&self, labels: &[Label<'_>]) {
        let labels = labels_for_c(labels);
        // SAFETY: the host is kept, and the labels are valid for the call.
        unsafe {
            sys::nd_agent_play_set_host_labels(self.as_ptr(), labels.as_ptr(), labels.len());
        }
    }

    /// Sets a variable of the host, or of its chart.
    pub fn set_variable(&self, chart: Option<ChartRef<'_>>, name: &CStr, value: f64) {
        let chart = chart.map_or(ptr::null_mut(), ChartRef::as_ptr);
        // SAFETY: the host and the chart are kept, and the name is valid for the call.
        unsafe { sys::nd_agent_play_set_variable(self.as_ptr(), chart, name.as_ptr(), value) }
    }

    /// Cloud gives the host an id. `is_whole`: it is also ready to talk about the host.
    pub fn give_id(&self, id: &[u8; 16], is_whole: bool) {
        // SAFETY: the host is kept, and the id is valid for the call.
        unsafe { sys::nd_agent_play_give_id(self.as_ptr(), id, is_whole) }
    }

    /// Somebody begins to remove the host, so nobody can pin it, or gives that up. Waits for who has pinned it.
    pub fn set_busy(&self, is_busy: bool) {
        // SAFETY: the host is kept.
        unsafe { sys::nd_agent_play_set_busy(self.as_ptr(), is_busy) }
    }

    /// Whether somebody has pinned the host. Waits for nobody.
    pub fn is_pinned(&self) -> bool {
        // SAFETY: the host is kept.
        unsafe { sys::nd_agent_play_is_pinned(self.as_ptr()) }
    }

    /// Notes what is new about the contexts of the host. The Agent does it each second.
    pub fn post_process_contexts(&self) {
        // SAFETY: the host is kept.
        unsafe { sys::rrdcontext_post_process_queued_contexts(self.as_ptr()) }
    }

    /// Makes a chart, or gives the one that is there what is new.
    pub fn make_chart(&self, of: &NewChart<'_>) -> NonNull<RRDSET> {
        let of = sys::PlayChart {
            kind: of.kind.as_ptr(),
            id: of.id.as_ptr(),
            name: or_null(of.name),
            family: of.family.as_ptr(),
            context: or_null(of.context),
            units: of.units.as_ptr(),
            module: or_null(of.module),
            every: of.every,
        };
        // SAFETY: the host is kept, and the texts are valid for the call.
        let chart = unsafe { sys::nd_agent_play_chart(self.as_ptr(), &of) };
        NonNull::new(chart).expect("the Agent makes the chart")
    }

    /// Frees the charts of the host that are deleted and that nobody uses any more, and counts the others.
    pub fn free_charts(&self) -> Charts {
        // SAFETY: the host is kept.
        unsafe { sys::nd_agent_play_free_charts(self.as_ptr()) }
    }
}

// Charts.

/// What a collector says of a chart.
#[derive(Clone, Copy)]
pub struct NewChart<'a> {
    /// The part of the id before the dot,
    pub kind: &'a CStr,
    /// and the part after it.
    pub id: &'a CStr,
    /// Without one it is the id.
    pub name: Option<&'a CStr>,
    /// The family.
    pub family: &'a CStr,
    /// Without one it is the id with its dot.
    pub context: Option<&'a CStr>,
    /// The units.
    pub units: &'a CStr,
    /// The module of the collector.
    pub module: Option<&'a CStr>,
    /// The seconds between two samples.
    pub every: i32,
}

/// What a collector says of a dimension.
#[derive(Clone, Copy)]
pub struct NewDimension<'a> {
    /// The id.
    pub id: &'a CStr,
    /// Without one it is the id.
    pub name: Option<&'a CStr>,
    /// A sample is stored times this,
    pub multiplier: i64,
    /// and divided by this.
    pub divisor: i64,
    /// As collectors name it.
    pub algorithm: &'a CStr,
}

/// A dimension of a chart.
///
/// Invariant: the dimension is there as long as its chart, and who keeps this does not use it longer.
#[derive(Clone, Copy)]
pub struct Dimension(NonNull<sys::RRDDIM>);

impl Dimension {
    /// Its id and its name.
    pub fn texts(&self) -> (&[u8], &[u8]) {
        let mut texts = sys::PlayDimensionTexts {
            id: Bytes::of(&[]),
            name: Bytes::of(&[]),
        };
        // SAFETY: the dimension is there, and its texts are valid as long as it is.
        unsafe {
            sys::nd_agent_play_dimension_texts(self.0.as_ptr(), &mut texts);
            (texts.id.get(), texts.name.get())
        }
    }

    /// One of its numbers.
    pub fn read(&self, reading: Reading) -> f64 {
        // SAFETY: the dimension is there.
        unsafe { sys::nd_agent_play_read_dimension(self.0.as_ptr(), reading) }
    }
}

/// Functions for the tests.
impl ChartRef<'_> {
    /// The chart has these labels, and no others.
    pub fn set_labels(self, labels: &[Label<'_>]) {
        let labels = labels_for_c(labels);
        // SAFETY: the chart is kept, and the labels are valid for the call.
        unsafe {
            sys::nd_agent_play_set_chart_labels(self.as_ptr(), labels.as_ptr(), labels.len());
        }
    }

    /// Adds a label, without a word to health.
    pub fn add_label(self, label: Label<'_>) {
        let label = labels_for_c(&[label]);
        // SAFETY: the chart is kept, and the label is valid for the call.
        unsafe { sys::nd_agent_play_add_chart_label(self.as_ptr(), label.as_ptr()) }
    }

    /// Makes a dimension, which must not be used longer than the chart.
    pub fn make_dimension(self, of: &NewDimension<'_>) -> Dimension {
        // SAFETY: the chart is kept, and the texts are valid for the call.
        let made = unsafe {
            sys::nd_agent_play_dimension(
                self.as_ptr(),
                of.id.as_ptr(),
                or_null(of.name),
                of.multiplier,
                of.divisor,
                of.algorithm.as_ptr(),
            )
        };
        Dimension(NonNull::new(made).expect("the Agent makes the dimension"))
    }

    /// Collects values of some of its dimensions, at a time in seconds.
    pub fn collect(self, now: i64, values: &[(Dimension, i64)]) {
        let dimensions: Vec<_> = values.iter().map(|(of, _)| of.0.as_ptr()).collect();
        let numbers: Vec<_> = values.iter().map(|(_, value)| *value).collect();
        let (of, numbers) = (dimensions.as_ptr(), numbers.as_ptr());
        // SAFETY: the chart is kept with its dimensions, and the lists are valid for the call.
        unsafe { sys::nd_agent_play_collect(self.as_ptr(), now, of, numbers, values.len()) }
    }

    /// The chart is not collected any more.
    pub fn retire(self) {
        // SAFETY: the chart is kept.
        unsafe { sys::nd_agent_play_retire_chart(self.as_ptr()) }
    }

    /// Deletes the chart, as the service thread does with one that is obsolete for long. Its memory stays as long as somebody uses it.
    pub fn delete(self) {
        // SAFETY: the chart is kept until now, and this value of it is gone after this.
        unsafe { sys::nd_agent_play_delete_chart(self.as_ptr()) }
    }
}

// Cloud.

/// The Agent gets an id of Cloud. Returns whether that worked.
pub fn claim(id: &CStr) -> bool {
    // SAFETY: the text is valid for the call.
    unsafe { sys::claim_id_set_str(id.as_ptr()) }
}

/// The connection to Cloud gets a message of this name.
pub fn take_from_cloud(name: &CStr, message: &[u8]) {
    // SAFETY: the name and the message are valid for the call.
    unsafe { sys::nd_agent_play_from_cloud(name.as_ptr(), Bytes::of(message)) }
}

/// What `netdatacli aclk-state json` says.
pub fn state_of_cloud() -> Vec<u8> {
    // SAFETY: the visitor gets its context.
    text_of(|visit, context| unsafe { sys::nd_agent_play_cloud_state(visit, context) })
}

// Questions.

/// A request to the API.
#[derive(Clone, Copy)]
pub struct Question<'a> {
    /// The path as in the URL.
    pub path: &'a CStr,
    /// The query as in the URL, without the `?`.
    pub query: &'a CStr,
    /// The body of a POST.
    pub payload: Option<&'a [u8]>,
    /// The bearer token.
    pub token: Option<&'a CStr>,
    /// Who asks may do everything. If not, it is somebody who is not signed in.
    pub has_all_rights: bool,
    /// The Agent is protected with bearer tokens during the request.
    pub is_protected: bool,
}

/// The answer to a request.
#[derive(Clone, Debug, Default)]
pub struct Answer {
    /// The HTTP status. For a tool of the MCP server, its own code.
    pub code: i32,
    /// When it expires, 0 if the web server decides.
    pub expires: i64,
    /// Nobody may keep it.
    pub is_not_cacheable: bool,
    /// The type of its content, as in HTTP. Empty for a tool.
    pub content_type: Vec<u8>,
    /// More lines of the header. Empty for a tool.
    pub header: Vec<u8>,
    /// What went wrong. Only for a tool.
    pub error: Vec<u8>,
    /// The answer itself.
    pub text: Vec<u8>,
}

fn answer_of(call: impl FnOnce(sys::PlayAnswerVisitor, *mut c_void)) -> Answer {
    unsafe extern "C" fn copy(context: *mut c_void, answer: *const sys::PlayAnswer) {
        // SAFETY: the context is the answer below, which nobody else uses during the call, and what C gives is valid for it.
        unsafe {
            let answer = &*answer;
            *context.cast::<Answer>() = Answer {
                code: answer.code,
                expires: answer.expires,
                is_not_cacheable: answer.is_not_cacheable,
                content_type: answer.content_type.get().into(),
                header: answer.header.get().into(),
                error: answer.error.get().into(),
                text: answer.text.get().into(),
            };
        }
    }

    let mut answer = Answer::default();
    call(copy, (&raw mut answer).cast());
    answer
}

/// Asks the API of the Agent on this thread. `is_client_there` may be asked while C holds locks.
pub fn ask(question: &Question<'_>, is_client_there: &dyn Fn() -> bool) -> Answer {
    unsafe extern "C" fn look(context: *mut c_void) -> bool {
        // SAFETY: the context is the reference to the function below, which is valid for the call.
        unsafe { (*context.cast::<&dyn Fn() -> bool>())() }
    }

    let mut is_client_there = is_client_there;
    let poll = Poll {
        context: (&raw mut is_client_there).cast(),
        go_on: look,
        _stop: std::marker::PhantomData,
    };
    let payload = question.payload.map(Bytes::of);
    let for_c = sys::PlayQuestion {
        path: question.path.as_ptr(),
        query: question.query.as_ptr(),
        payload: payload.as_ref().map_or(ptr::null(), ptr::from_ref),
        token: or_null(question.token),
        has_all_rights: question.has_all_rights,
        is_protected: question.is_protected,
        poll: &poll,
    };
    // SAFETY: the question is valid for the call, and the visitor gets its context.
    answer_of(|visit, context| unsafe { sys::nd_agent_play_ask(&for_c, visit, context) })
}

/// Has a tool of the MCP server answer. `call`: a JSON object with its `name` and its `arguments`.
pub fn call_tool(call: &CStr) -> Answer {
    answer_of(|visit, context| {
        // SAFETY: the text is valid for the call, and the visitor gets its context.
        unsafe { sys::nd_agent_play_call_tool(call.as_ptr(), visit, context) }
    })
}

/// The answer to a query of PromQL at a time in seconds. `None` in a build without PromQL.
pub fn query(query: &CStr, now: i64) -> Option<Vec<u8>> {
    text_if_built(|visit, context| {
        // SAFETY: the text is valid for the call, and the visitor gets its context.
        unsafe { sys::nd_agent_play_query(query.as_ptr(), now, visit, context) }
    })
}

/// The operations of PromQL end, and no other begins. Returns false in a build without PromQL.
pub fn end_queries() -> bool {
    // SAFETY: it has no conditions.
    unsafe { sys::nd_agent_play_end_queries() }
}
