// SPDX-License-Identifier: GPL-3.0-or-later
//! What a test has other parts of the Agent do: collectors, children that connect, METASYNC, Cloud, and who asks the API. Only for
//! builds with the feature `agent-tests`: `src/daemon/play-rust-test.c`, and functions of `src/aclk/aclk.c`, `src/claim/claim_id.c`,
//! `src/database/contexts/rrdcontext-worker.c`, `src/database/sqlite/sqlite_metadata.c`, `src/libnetdata/clocks/clocks.c` and
//! `src/streaming/stream-control.c`.
//!
//! All texts that are no `Bytes` end with a NUL. Functions without a word about it take any lock that the Agent has, and are called
//! without one. A host and a chart are valid until the test removes them.
use super::charts::{RRDSET, Reading};
use super::hosts::RRDHOST;
use super::*;

agent_types! {
    /// A dimension of a chart.
    RRDDIM = struct rrddim;
    /// The connection of a child.
    RECEIVER = struct receiver_state;
}

/// A label.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct PlayLabel {
    /// Its name.
    pub name: *const c_char,
    /// Its value.
    pub value: *const c_char,
}

/// What a collector says of a chart.
#[repr(C)]
pub struct PlayChart {
    /// The part of the id before the dot,
    pub kind: *const c_char,
    /// and the part after it.
    pub id: *const c_char,
    /// Null for none.
    pub name: *const c_char,
    /// Its family.
    pub family: *const c_char,
    /// Null for none.
    pub context: *const c_char,
    /// The units of its values.
    pub units: *const c_char,
    /// The module of the collector. Null for none.
    pub module: *const c_char,
    /// The seconds between two samples.
    pub every: i32,
}

/// The texts of a dimension. They are valid as long as the chart, or until it gets another name.
#[repr(C)]
pub struct PlayDimensionTexts {
    /// Its id.
    pub id: Bytes,
    /// Its name.
    pub name: Bytes,
}

/// How many charts of a host are in memory.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlayCharts {
    /// How many times somebody uses one.
    pub used: usize,
    /// Those that are deleted and not freed yet.
    pub deleted: usize,
}

/// A request to the API.
#[repr(C)]
pub struct PlayQuestion {
    /// The path as in the URL.
    pub path: *const c_char,
    /// The query as in the URL, without the `?`.
    pub query: *const c_char,
    /// The body of a POST. Null for a GET.
    pub payload: *const Bytes,
    /// The bearer token. Null for none.
    pub token: *const c_char,
    /// Who asks may do everything. If not, it is somebody who is not signed in.
    pub has_all_rights: bool,
    /// The Agent is protected with bearer tokens during the request.
    pub is_protected: bool,
    /// Whether the client still waits.
    pub poll: *const Poll<'static>,
}

/// The answer to a request.
#[repr(C)]
pub struct PlayAnswer {
    /// The HTTP status. For a tool of the MCP server, its own code.
    pub code: i32,
    /// When it expires, 0 if the web server decides.
    pub expires: i64,
    /// Nobody may keep it.
    pub is_not_cacheable: bool,
    /// The type of its content, as in HTTP. Empty for a tool.
    pub content_type: Bytes,
    /// More lines of the header. Empty for a tool.
    pub header: Bytes,
    /// What went wrong. Only for a tool.
    pub error: Bytes,
    /// The answer itself.
    pub text: Bytes,
}

/// Gets an answer. It is valid for the call.
pub type PlayAnswerVisitor = unsafe extern "C" fn(context: *mut c_void, answer: *const PlayAnswer);

/// Gets a text. It is valid for the call.
pub type PlayTextVisitor = unsafe extern "C" fn(context: *mut c_void, text: Bytes);

/// What the connection to Cloud returns for a message that the client cannot send now.
pub const PLAY_CANNOT_SEND: i32 = -8;
/// The same for one that is too large.
pub const PLAY_TOO_LARGE: i32 = -6;
/// The same without a connection.
pub const PLAY_NOT_CONNECTED: i32 = -1;

unsafe extern "C" {
    // The Agent.

    /// Sets both clocks of the Agent in microseconds. From the first call on, they only move when a test sets them, and by a
    /// microsecond at each look.
    pub fn test_clock_set(realtime_ut: u64, monotonic_ut: u64);

    /// Whether the monotonic clock goes on by itself.
    pub fn test_clock_let_go(goes: bool);

    /// How far the monotonic clock goes at each look, 1 at the start.
    pub fn test_clock_set_step(step_ut: u64);

    /// The Agent starts now, and keeps `history` samples of each dimension in memory. Before anything else of it is made.
    pub fn nd_agent_play_begin(history: i32);

    /// Makes what the Agent has before health starts. The directories of the alerts are in `directory`.
    pub fn nd_agent_play_prepare(directory: *const c_char);

    /// The end of `nd_agent_play_prepare`.
    pub fn nd_agent_play_finish();

    /// Reads the settings, the alerts and the silencers of health.
    pub fn health_plugin_init();

    /// Reads the alerts of both kinds again.
    pub fn health_plugin_reload();

    /// Reads the alerts of `alerts.d`, and gives to `visit` what is wrong with them. Returns false in a build without
    /// them.
    pub fn nd_agent_play_load_alerts_d(visit: PlayTextVisitor, context: *mut c_void) -> bool;

    /// The Agent is told to end: by a signal, or else by a command.
    pub fn nd_agent_play_end(is_signal: bool);

    /// Ends the process at once, without a word to anybody.
    pub fn nd_agent_play_crash() -> !;

    /// Gives free memory back to the system, and returns how many users the texts of the Agent have.
    pub fn nd_agent_play_users_of_texts() -> usize;

    /// A query over all tiers of the Agent begins, which makes health wait.
    pub fn stream_control_backfill_query_started();

    /// It ends.
    pub fn stream_control_backfill_query_finished();

    // The database.

    /// Opens the files of the Agent's database in place of the one in memory. Returns whether that worked.
    pub fn nd_agent_play_open_database() -> bool;

    /// SQLite takes the time of `unixepoch()` from the clock of the Agent. Returns whether that worked.
    pub fn nd_agent_play_set_clock_of_database() -> bool;

    /// Copies the Agent's database to a file, or from it. Returns whether that worked.
    pub fn nd_agent_play_copy_database(filename: *const c_char, is_saved: bool) -> bool;

    /// Runs statements in the Agent's database, or in the file, which is null otherwise. Gives to `visit` what went wrong.
    pub fn nd_agent_play_sql(
        filename: *const c_char,
        sql: *const c_char,
        visit: PlayTextVisitor,
        context: *mut c_void,
    );

    /// Starts METASYNC.
    pub fn nd_agent_play_start_metasync();

    /// METASYNC saves what waits now. Returns when that is done.
    pub fn metadata_scan_for_scenario();

    /// Stops METASYNC, after it has saved what waits.
    pub fn metadata_sync_shutdown();

    /// Calls `run` during a transaction of METASYNC that fails.
    pub fn metadata_unittest_failed_transaction(
        run: unsafe extern "C" fn(context: *mut c_void),
        context: *mut c_void,
    );

    /// Loads the nodes that only the database knows.
    pub fn nd_agent_play_load_archived_hosts();

    // Nodes.

    /// Makes a virtual node, which counts as online without a connection. Returns null if that fails.
    pub fn nd_agent_play_virtual_node(name: *const c_char, guid: *const c_char) -> *mut RRDHOST;

    /// A child connects, with what `stream.conf` says about the API key `health-trace`: what its receiver does before the first line.
    /// `before`: the connection that it has already, which ends, or null. `is_refused`: the service thread is busy with the host.
    ///
    /// Writes the connection, which is null when it was refused, and which `nd_agent_play_disconnect` gives back. Returns null, and writes
    /// nothing, if the child was connected although it had to be refused, or the other way round.
    pub fn nd_agent_play_connect(
        name: *const c_char,
        guid: *const c_char,
        before: *mut RECEIVER,
        is_refused: bool,
        connection: *mut *mut RECEIVER,
    ) -> *mut RRDHOST;

    /// The connection of a child ends, and is freed.
    pub fn nd_agent_play_disconnect(connection: *mut RECEIVER);

    /// The host with this GUID. Null if there is none.
    pub fn nd_agent_play_find_host(guid: *const c_char) -> *mut RRDHOST;

    /// Removes a host that is offline, as `netdatacli remove-stale-node`. Returns false if somebody uses it.
    pub fn nd_agent_play_remove_host(host: *mut RRDHOST) -> bool;

    /// The host keeps nothing but its history, as when it is offline for long.
    pub fn nd_agent_play_archive_host(host: *mut RRDHOST);

    /// Whether a virtual node is online.
    pub fn nd_agent_play_set_online(host: *mut RRDHOST, is_online: bool);

    /// Whether the contexts of the host are loaded from the database. Else they are being loaded.
    pub fn nd_agent_play_set_loaded(host: *mut RRDHOST, is_loaded: bool);

    /// Where the host is: the name of its time zone, the short one, and the seconds to UTC.
    pub fn nd_agent_play_set_timezone(
        host: *mut RRDHOST,
        name: *const c_char,
        short: *const c_char,
        offset: i32,
    );

    /// The host has these labels, and no others of the kind.
    pub fn nd_agent_play_set_host_labels(
        host: *mut RRDHOST,
        labels: *const PlayLabel,
        count: usize,
    );

    /// Sets a variable of the host, or of its chart if that is not null.
    pub fn nd_agent_play_set_variable(
        host: *mut RRDHOST,
        chart: *mut RRDSET,
        name: *const c_char,
        value: f64,
    );

    /// Cloud gives the host an id. `is_whole`: it is also ready to talk about the host.
    pub fn nd_agent_play_give_id(host: *mut RRDHOST, id: *const [u8; 16], is_whole: bool);

    /// Somebody begins to remove the host, so nobody can pin it, or gives that up. Waits for who has pinned it. In between
    /// the caller holds the lock of what the host is kept with, `metadata_lifetime_lock`.
    pub fn nd_agent_play_set_busy(host: *mut RRDHOST, is_busy: bool);

    /// Whether somebody has pinned the host. Waits for nobody.
    pub fn nd_agent_play_is_pinned(host: *mut RRDHOST) -> bool;

    /// Notes what is new about the contexts of the host. The Agent does it each second.
    pub fn rrdcontext_post_process_queued_contexts(host: *mut RRDHOST);

    // Charts.

    /// Makes a chart, or gives the one that is there what is new.
    pub fn nd_agent_play_chart(host: *mut RRDHOST, of: *const PlayChart) -> *mut RRDSET;

    /// The chart has these labels, and no others.
    pub fn nd_agent_play_set_chart_labels(
        chart: *mut RRDSET,
        labels: *const PlayLabel,
        count: usize,
    );

    /// Adds a label to the chart, without a word to health.
    pub fn nd_agent_play_add_chart_label(chart: *mut RRDSET, label: *const PlayLabel);

    /// Makes a dimension. It is valid as long as the chart. `name`: null for none. `algorithm`: as collectors name it.
    pub fn nd_agent_play_dimension(
        chart: *mut RRDSET,
        id: *const c_char,
        name: *const c_char,
        multiplier: i64,
        divisor: i64,
        algorithm: *const c_char,
    ) -> *mut RRDDIM;

    /// Writes the texts of a dimension.
    pub fn nd_agent_play_dimension_texts(dimension: *mut RRDDIM, texts: *mut PlayDimensionTexts);

    /// A number of a dimension.
    pub fn nd_agent_play_read_dimension(dimension: *mut RRDDIM, reading: Reading) -> f64;

    /// Collects values of some dimensions of the chart, at a time in seconds.
    pub fn nd_agent_play_collect(
        chart: *mut RRDSET,
        now: i64,
        dimensions: *const *mut RRDDIM,
        values: *const i64,
        count: usize,
    );

    /// The chart is not collected any more.
    pub fn nd_agent_play_retire_chart(chart: *mut RRDSET);

    /// Deletes the chart, as the service thread does with one that is obsolete for long. Its memory stays as long as somebody uses it.
    pub fn nd_agent_play_delete_chart(chart: *mut RRDSET);

    /// Frees the charts of the host that are deleted and that nobody uses any more, and counts the others.
    pub fn nd_agent_play_free_charts(host: *mut RRDHOST) -> PlayCharts;

    // Cloud.

    /// The Agent gets an id of Cloud. Returns whether that worked.
    pub fn claim_id_set_str(id: *const c_char) -> bool;

    /// The connection to Cloud gets a message of this name.
    pub fn nd_agent_play_from_cloud(name: *const c_char, message: Bytes);

    /// Gives to `visit` what `netdatacli aclk-state json` says.
    pub fn nd_agent_play_cloud_state(visit: PlayTextVisitor, context: *mut c_void);

    // Questions.

    /// Asks the API of the Agent, on the calling thread, and gives the answer to `visit`. Asks the `Poll`, also with locks held.
    pub fn nd_agent_play_ask(
        question: *const PlayQuestion,
        visit: PlayAnswerVisitor,
        context: *mut c_void,
    );

    /// Has a tool of the MCP server answer. `call`: a JSON object with its `name` and its `arguments`.
    pub fn nd_agent_play_call_tool(
        call: *const c_char,
        visit: PlayAnswerVisitor,
        context: *mut c_void,
    );

    /// Gives to `visit` the answer to a query of PromQL at a time in seconds. Returns false in a build without PromQL.
    pub fn nd_agent_play_query(
        query: *const c_char,
        now: i64,
        visit: PlayTextVisitor,
        context: *mut c_void,
    ) -> bool;

    /// The operations of PromQL end, and no other begins. Returns false in a build without PromQL.
    pub fn nd_agent_play_end_queries() -> bool;
}
