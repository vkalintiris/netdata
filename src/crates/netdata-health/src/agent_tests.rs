// SPDX-License-Identifier: GPL-3.0-or-later
//! What `-W healthconfigtest` of the Agent runs, and `-W unittest` too: health beside other threads. A scenario has only one.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::entry::{Host, clock, lock};
use crate::interface::{self as c, Bytes, ChartCounts, ChartState, Command, Kind, SqlEnd};
use crate::node::shown_chart_of;
use crate::sql::{self, Prepared, Statement};
use crate::{answers, page, shown};

/// A thread that is not blocked is done long before. The limit only bounds a blocked one.
const LIMIT: Duration = Duration::from_secs(10);

/// The Agent itself, whose engine is never freed.
#[derive(Clone, Copy)]
struct Test {
    host: *mut c::RRDHOST,
    of: &'static Host,
}

/// A connection to the database of the Agent, or null: then the statement finds it.
#[derive(Clone, Copy)]
struct Connection(*mut c_void);

// SAFETY: any thread may use the database of the Agent.
unsafe impl Send for Connection {}

/// Returns how many tests failed, and says which.
///
/// # Safety
/// The host is that of the Agent, `of` is what Rust has of it, and `database` is the connection to the database of the Agent.
pub(crate) unsafe fn run(host: *mut c::RRDHOST, of: &'static Host, database: *mut c_void) -> usize {
    let test = Test { host, of };
    // the other tests of the Agent want no alerts
    of.life.switch(true);
    let results = [
        (
            "who reads alerts does not wait for the database",
            test.reader_does_not_wait(),
        ),
        (
            "a chart is deleted during an evaluation",
            test.chart_is_deleted_during_evaluation(),
        ),
        (
            "a row of health.d stays when the transaction of METASYNC fails",
            row_stays(Connection(std::ptr::null_mut())),
        ),
        (
            "a row of alerts.d stays when the transaction of METASYNC fails",
            row_stays(Connection(database)),
        ),
        (
            "who frees a chart waits for who uses it",
            shown::does_who_frees_wait(),
        ),
    ];
    of.life.switch(false);

    let failed = results.iter().filter(|(_, passed)| !passed);
    for (name, _) in failed.clone() {
        eprintln!("FAILED [health]: {name}");
    }
    eprintln!(
        "Tests of health: {} of {} failed",
        failed.clone().count(),
        results.len()
    );
    failed.count()
}

fn answer(command: Command, alert: &str, added: &str, payload: &str) -> u16 {
    let request = page::Request {
        command,
        alert: alert.as_bytes(),
        added: added.as_bytes(),
        payload: payload.as_bytes(),
        source: b"unittest",
        is_saved: false,
    };
    page::answer(Kind::HealthD, &request).status
}

fn add_alert(name: &str, chart: &str) -> bool {
    let payload = r#"{"format_version":1,"rules":[{"enabled":true,"type":"instance","config":{
        "match":{"on":"CHART","host_labels":"*","instance_labels":"*"},
        "value":{"database_lookup":{"after":-60,"before":0,"time_group":"average","dims_group":"sum",
            "data_source":"samples","options":[],"dimensions":"*"},"units":"","update_every":1},
        "conditions":{"warning_condition":"$this > 80","critical_condition":""},
        "action":{"recipient":""}}}]}"#
        .replace("CHART", chart);
    answer(Command::Add, "", name, &payload) == page::ACCEPTED
}

fn remove_alert(name: &str) -> bool {
    answer(Command::Remove, name, "", "") == page::OK
}

/// A new chart of the Agent.
fn chart(id: &str) -> *mut c::RRDSET {
    // SAFETY: the text is valid for the call.
    unsafe { c::nd_health_test_chart(Bytes::of(id.as_bytes())) }
}

/// Safety: the memory of the chart is there.
unsafe fn counts(chart: *mut c::RRDSET) -> ChartCounts {
    // SAFETY: the caller promises it.
    let shown = unsafe { shown_chart_of(chart) };
    shown.map_or_else(ChartCounts::default, |shown| shown.counts())
}

impl Test {
    /// As the health thread does it with a new chart. Safety: the chart is valid.
    unsafe fn attach(self, chart: *mut c::RRDSET) {
        // SAFETY: the caller promises it, and the host is that of the Agent.
        unsafe { self.of.attach(self.host, chart, b"") };
    }

    /// A new alert may need its number from the database. Who reads the alerts does not wait for that: it once stopped the Agent.
    fn reader_does_not_wait(self) -> bool {
        const NAME: &str = "unittest_health_number";

        // the log does not know the chart, so the number is looked up
        let id = format!("unittest_health.number{}", clock());
        if !add_alert(NAME, &id) {
            return false;
        }
        let chart = chart(&id);

        let of = self.of;
        // for each time that a number is looked up: whether somebody could read meanwhile
        let was_read = Arc::new(Mutex::new(Vec::new()));
        let result = was_read.clone();
        let look = move |sql: &str| {
            if sql.contains("FROM health_log WHERE host_id = @host_id AND chart = @chart") {
                let (done, is_done) = mpsc::channel();
                thread::spawn(move || {
                    answers::charts::counts(Some(&of.alerts), &of.log.node);
                    // nobody waits any more if this took too long
                    let _ = done.send(());
                });
                lock(&result).push(is_done.recv_timeout(LIMIT).is_ok());
            }
        };
        *lock(&sql::BEFORE_EACH) = Some(Arc::new(look));
        // SAFETY: the chart is valid.
        unsafe { self.attach(chart) };
        *lock(&sql::BEFORE_EACH) = None;

        // SAFETY: the chart is valid until it is deleted, and nobody uses it after that.
        let has_alert = unsafe {
            let has_alert = counts(chart).other == 1;
            c::nd_health_test_delete_chart(chart);
            has_alert
        };
        remove_alert(NAME) && has_alert && *lock(&was_read) == [true]
    }

    /// The evaluation may still use a chart that is deleted meanwhile, so the service thread cannot free it at once. It does the next
    /// time.
    fn chart_is_deleted_during_evaluation(self) -> bool {
        const NAME: &str = "unittest_health_deleted";
        const CHART: &str = "unittest_health.deleted";

        if !add_alert(NAME, CHART) {
            return false;
        }
        // SAFETY: nothing is asked of the caller.
        let before = unsafe { c::nd_health_test_charts() };

        let chart = chart(CHART);
        // an edit of a rule can come while the node goes offline
        self.of.life.switch(false);
        // SAFETY: the chart is valid.
        let has_none_while_off = unsafe {
            self.attach(chart);
            counts(chart).other == 0
        };

        self.of.life.switch(true);
        // SAFETY: the chart is valid until it is deleted, and its memory stays until the next collection.
        let (has_alert, after) = unsafe {
            self.attach(chart);
            let has_alert = counts(chart).other == 1;
            self.of
                .with_engine(self.host, |_| c::nd_health_test_delete_chart(chart));
            (has_alert, counts(chart))
        };
        let is_deleted = !self.has_chart(CHART);
        let has_no_alert = after.clear + after.warning + after.critical + after.other == 0;

        // SAFETY: nothing is asked of the caller.
        let charts = unsafe { c::nd_health_test_charts() };
        let is_freed = charts.deleted == 0 && charts.used == before.used;
        remove_alert(NAME)
            && has_none_while_off
            && has_alert
            && is_deleted
            && has_no_alert
            && is_freed
    }

    fn has_chart(self, id: &str) -> bool {
        // SAFETY: the host is valid, and so are the texts for the call.
        unsafe {
            let guid = c::nd_health_node_state(self.host).guid;
            let mut state = std::mem::MaybeUninit::<ChartState>::uninit();
            c::nd_health_chart(guid, Bytes::of(id.as_bytes()), state.as_mut_ptr())
        }
    }
}

/// What others write while METASYNC stores charts stays, also if the transaction of METASYNC fails.
fn row_stays(connection: Connection) -> bool {
    const COUNT: Statement =
        Statement::new("SELECT 1 FROM alert_hash WHERE alarm = 'unittest_health_row'");
    const DELETE: Statement =
        Statement::new("DELETE FROM alert_hash WHERE alarm = 'unittest_health_row'");

    struct Writer {
        connection: Connection,
        thread: Option<JoinHandle<bool>>,
    }

    /// Lets another thread write a row. `context` points to a `Writer`.
    unsafe extern "C" fn start(context: *mut c_void) {
        static IS_WRITTEN: AtomicBool = AtomicBool::new(false);

        // SAFETY: the caller gave it, and does not use it meanwhile.
        let writer = unsafe { &mut *context.cast::<Writer>() };
        let connection = writer.connection;
        IS_WRITTEN.store(false, Ordering::Release);
        writer.thread = Some(thread::spawn(move || {
            let is_written = write(connection);
            IS_WRITTEN.store(true, Ordering::Release);
            is_written
        }));
        // one that does not wait for the transaction is done long before
        for _ in 0..200 {
            if IS_WRITTEN.load(Ordering::Acquire) {
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn write(connection: Connection) -> bool {
        const INSERT: &str =
            "INSERT INTO alert_hash (hash_id, alarm) VALUES (x'00', 'unittest_health_row')";

        if connection.0.is_null() {
            return Statement::new(INSERT).run_only(&[]);
        }
        // SAFETY: it is the connection to the database of the Agent, which stays open.
        let insert = unsafe { Prepared::on(connection.0, INSERT) };
        insert.run_while(&[], |_| true) == SqlEnd::Done
    }

    let mut writer = Writer {
        connection,
        thread: None,
    };
    // SAFETY: the function gets what it expects, during the call.
    unsafe { c::nd_health_test_failed_transaction(start, (&raw mut writer).cast()) };
    let is_written = writer.thread.is_some_and(|it| it.join().unwrap_or(false));

    let mut rows = 0;
    let is_read = COUNT.run(&[], |_| rows += 1);
    DELETE.run_only(&[]) && is_written && is_read && rows == 1
}
