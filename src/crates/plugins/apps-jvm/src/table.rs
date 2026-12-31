// SPDX-License-Identifier: GPL-3.0-or-later
//! The `jvm` Function: a table of the JVMs of the last collection.
//!
//! A query reads nothing of the system and starts no work. It only asks how old the collection is.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use netdata_plugin_types::HttpAccess;
use serde_json::{Map, Value, json};

use crate::history::Admission;
use crate::identity::Labels;
use crate::monitor::{complete_signals, wall_ms};
use crate::perfdata::{DecodeError, Signal};
use crate::pool::{Miss, ReaderState};
use crate::source::SourceError;

pub const FUNCTION_NAME: &str = "jvm";
pub const FUNCTION_HELP: &str = "Compare estimated JVM heap use, process RSS and live platform threads. Open a row for collection details.";
/// The priority in the declaration of the Function. Its tags are `top`, its timeout the usual.
pub const FUNCTION_PRIORITY: u32 = 10;

/// What a user needs to call the Function; the same as for `processes`.
pub fn function_access() -> HttpAccess {
    HttpAccess::SIGNED_ID | HttpAccess::SAME_SPACE | HttpAccess::SENSITIVE_DATA
}

/// The answer to a call, whatever its status.
#[derive(Clone, Debug, PartialEq)]
pub struct FunctionReply {
    pub status: u16,
    /// `application/json`.
    pub body: String,
    /// Unix time in seconds.
    pub expires: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    Unknown,
    Advancing,
    Repeated,
    Stalled,
}

#[derive(Debug)]
pub(crate) struct Row {
    pub labels: Labels,
    pub pid: u32,
    pub start_ticks: u64,
    pub rss_bytes: Option<u64>,
    /// The latest result that is not too old.
    pub outcome: Option<Result<crate::perfdata::Reading, Miss>>,
    pub progress: Progress,
    pub admission: Admission,
    pub key: Option<String>,
    pub last_read: Option<(Duration, u64)>,
    /// `None` if there is no counter.
    pub baseline: Option<bool>,
    pub contexts: Vec<&'static str>,
}

#[derive(Debug, Default)]
pub(crate) struct Snapshot {
    pub taken: Option<Duration>,
    pub partial: bool,
    pub deferred: u64,
    pub excluded: u64,
    pub reader: ReaderState,
    pub rows: Vec<Row>,
}

#[derive(Clone)]
pub struct Table {
    snapshot: Arc<Mutex<Snapshot>>,
    interval: Duration,
    boot_seconds: Option<u64>,
    clock_ticks: u64,
}

fn reader_name(state: ReaderState) -> &'static str {
    match state {
        ReaderState::Offline => "Offline",
        ReaderState::Online => "Online",
        ReaderState::Lost => "Lost",
        ReaderState::Incompatible => "Incompatible",
    }
}

fn admission_name(admission: Admission) -> &'static str {
    match admission {
        Admission::Admitted => "Admitted",
        Admission::Observing => "Observing",
        Admission::Uncertain => "Uncertain owner",
        Admission::Limited => "History limit",
        Admission::AwaitingRead => "Awaiting read",
    }
}

fn miss_name(miss: Miss) -> &'static str {
    match miss {
        Miss::Source(SourceError::NoFile) => "No file",
        Miss::Source(SourceError::Denied) => "Denied",
        Miss::Source(SourceError::Limit) => "Read limit",
        Miss::Source(SourceError::Ambiguous) => "Ambiguous source",
        Miss::Decode(DecodeError::Malformed) => "Malformed",
        Miss::Decode(DecodeError::Unsupported) => "Unsupported format",
        Miss::Decode(DecodeError::Incomplete) => "Incomplete",
        Miss::Decode(DecodeError::Changed) => "Changing",
        Miss::Decode(DecodeError::Limit) => "Decode limit",
        Miss::Decode(DecodeError::Duplicate) => "Duplicate field",
        Miss::TimedOut => "Timed out",
        Miss::ReaderExited => "Reader exited",
        Miss::Channel => "Channel error",
        Miss::BadReply => "Invalid response",
    }
}

fn signal_name(signal: Signal) -> &'static str {
    match signal {
        Signal::Missing => "Missing",
        Signal::Present(_) => "Available",
        Signal::Invalid => "Invalid",
        Signal::Unsupported => "Unsupported",
    }
}

fn error(status: u16, message: &str) -> (u16, Value) {
    (status, json!({"status": status, "error_message": message}))
}

struct Column {
    key: &'static str,
    name: &'static str,
    kind: &'static str,
    units: Option<&'static str>,
    visible: bool,
}

const fn column(
    key: &'static str,
    name: &'static str,
    kind: &'static str,
    units: Option<&'static str>,
    visible: bool,
) -> Column {
    Column {
        key,
        name,
        kind,
        units,
        visible,
    }
}

const BAR: &str = "bar-with-integer";
const COLUMNS: [Column; 21] = [
    column("Workload", "Workload", "string", None, true),
    column("PID", "PID", "integer", None, true),
    column("Status", "Status", "string", None, true),
    column("HeapUsed", "Heap", BAR, Some("bytes"), true),
    column("RSS", "RSS", BAR, Some("bytes"), true),
    column("LiveThreads", "Threads", BAR, None, true),
    column("Started", "Started", "timestamp", Some("ms"), true),
    column("ID", "ID", "string", None, false),
    column("Admission", "Admission", "string", None, false),
    column("Read", "Read", "string", None, false),
    column("Age", "Sample age", "integer", Some("ms"), false),
    column("LastRead", "Last read", "timestamp", Some("ms"), false),
    column("Progress", "Progress", "string", None, false),
    column("Heap", "Heap status", "string", None, false),
    column("Young", "Young GC status", "string", None, false),
    column("Full", "Full GC status", "string", None, false),
    column("G1Phases", "G1 phases status", "string", None, false),
    column("Threads", "Thread status", "string", None, false),
    column("Classes", "Class status", "string", None, false),
    column("Rates", "Rates", "string", None, false),
    column("ChartContexts", "Chart contexts", "array", None, false),
];

fn columns(rows: &[Vec<Value>]) -> Value {
    let mut all = Map::new();
    for (index, column) in COLUMNS.iter().enumerate() {
        let bar = column.kind == BAR;
        let timestamp = column.kind == "timestamp";
        let dummy = column.key == "ChartContexts";
        let transform = if timestamp {
            "datetime"
        } else if bar || column.kind == "integer" {
            "number"
        } else {
            "none"
        };
        let filter = if timestamp || dummy {
            "none"
        } else if bar {
            "range"
        } else {
            "multiselect"
        };
        let mut options = Map::new();
        options.insert("transform".into(), transform.into());
        options.insert(
            "decimal_points".into(),
            u64::from(bar && column.units.is_some()).into(),
        );
        options.insert("default_value".into(), "—".into());
        let mut field = json!({
            "index": index,
            "unique_key": column.key == "PID",
            "name": column.name,
            "visible": column.visible,
            "type": column.kind,
            "visualization": if bar { "bar" } else { "value" },
            "sort": if bar { "descending" } else { "ascending" },
            "sortable": true,
            "sticky": column.key == "Workload",
            "summary": if bar || timestamp { "max" } else { "count" },
            "filter": filter,
            "full_width": false,
            "wrap": column.key == "ID",
            "default_expanded_filter": false,
        });
        if let Some(field) = field.as_object_mut() {
            if let Some(units) = column.units {
                field.insert("units".into(), units.into());
                options.insert("units".into(), units.into());
            }
            if bar {
                let largest = rows.iter().filter_map(|r| r.get(index)?.as_u64()).max();
                field.insert("max".into(), largest.unwrap_or(0).max(1).into());
            }
            if dummy {
                field.insert("dummy".into(), true.into());
            }
            field.insert("value_options".into(), Value::Object(options));
        }
        all.insert(column.key.into(), field);
    }
    Value::Object(all)
}

impl Table {
    pub(crate) fn new(interval: Duration, boot_seconds: Option<u64>, clock_ticks: u64) -> Table {
        Table {
            snapshot: Arc::default(),
            interval,
            boot_seconds,
            clock_ticks,
        }
    }

    pub(crate) fn set(&self, snapshot: Snapshot) {
        // a snapshot is replaced whole, so a poisoned lock holds a usable one
        *self.snapshot.lock().unwrap_or_else(PoisonError::into_inner) = snapshot;
    }

    /// Answers a call. `function` is the whole text of the call, such as `jvm info`.
    pub fn answer(&self, function: &str, access: HttpAccess, has_payload: bool) -> FunctionReply {
        let now = rustix::time::clock_gettime(rustix::time::ClockId::Boottime);
        let now = Duration::new(
            u64::try_from(now.tv_sec).unwrap_or(0),
            u32::try_from(now.tv_nsec).unwrap_or(0),
        );
        self.answer_at(function, access, has_payload, now)
    }

    /// [`Table::answer`] with the caller's time since boot.
    pub fn answer_at(
        &self,
        function: &str,
        access: HttpAccess,
        has_payload: bool,
        now: Duration,
    ) -> FunctionReply {
        let expires = wall_ms() / 1000;
        let info = function == "jvm info";
        let (status, mut body) = if !access.contains(function_access()) {
            error(403, "Access denied")
        } else if has_payload || (!info && function != FUNCTION_NAME) {
            error(400, "Expected jvm or jvm info")
        } else {
            let mut body = json!({
                "status": 200,
                "type": "table",
                "update_every": self.interval.as_secs(),
                "has_history": false,
                "help": FUNCTION_HELP,
                "v": 1,
                "show_ids": false,
                "accepted_params": [],
                "required_params": [],
                "expires": expires,
            });
            if !info {
                if let Some(body) = body.as_object_mut() {
                    self.table(body, now);
                }
            }
            (200, body)
        };
        if status != 200 {
            body["status"] = status.into();
        }
        FunctionReply {
            status,
            body: body.to_string(),
            expires,
        }
    }

    fn table(&self, body: &mut Map<String, Value>, now: Duration) {
        let snapshot = self.snapshot.lock().unwrap_or_else(PoisonError::into_inner);
        let lifetime = self.interval * 3 / 2;
        let current = snapshot
            .taken
            .is_some_and(|taken| now.checked_sub(taken).is_some_and(|age| age <= lifetime));
        let discovery = if !current {
            "Unavailable"
        } else if snapshot.partial {
            "Partial"
        } else if snapshot.deferred > 0 {
            "Clipped"
        } else {
            "Complete"
        };
        let rows: Vec<Vec<Value>> = snapshot
            .rows
            .iter()
            .map(|row| self.row(row, snapshot.reader, current, now))
            .collect();
        body.insert("discovery".into(), discovery.into());
        body.insert("reader".into(), reader_name(snapshot.reader).into());
        body.insert("excluded".into(), snapshot.excluded.into());
        body.insert("omitted".into(), snapshot.deferred.into());
        // nothing of a collection is ever dropped on the way out
        body.insert("output_drops".into(), 0.into());
        body.insert(
            "row_charts".into(),
            json!({"column": "ID", "label": "jvm_id", "contexts_column": "ChartContexts", "title_column": "Workload"}),
        );
        body.insert("columns".into(), columns(&rows));
        body.insert("data".into(), rows.into());
        body.insert("default_sort_column".into(), "HeapUsed".into());
    }

    fn row(&self, row: &Row, reader: ReaderState, current: bool, now: Duration) -> Vec<Value> {
        let reading = match &row.outcome {
            Some(Ok(reading)) => Some(reading),
            _ => None,
        };
        // a reading is taken in one collection after it was made, so up to two intervals are usual
        let aged = row
            .last_read
            .is_some_and(|(at, _)| now.saturating_sub(at) > self.interval * 5 / 2);
        let fresh = reading.filter(|_| current && !aged && row.progress != Progress::Stalled);
        let read = if !current {
            "Unconfirmed"
        } else if reader != ReaderState::Online {
            reader_name(reader)
        } else {
            match &row.outcome {
                None if row.last_read.is_some() => "Expired",
                None => "Waiting",
                Some(Err(miss)) => miss_name(*miss),
                Some(Ok(_)) if aged => "Expired",
                Some(Ok(_)) if fresh.is_none() => "Stalled",
                Some(Ok(_)) => "Read",
            }
        };
        let status = match fresh {
            Some(_) if row.admission != Admission::Admitted => admission_name(row.admission),
            Some(reading) if complete_signals(reading) => "Collecting",
            Some(_) => "Partial",
            None => read,
        };
        let labels = &row.labels;
        let workload = [
            &labels.service_name,
            &labels.container_name,
            &labels.image,
            &labels.jvm_name,
        ]
        .into_iter()
        .find(|name| !name.is_empty())
        .cloned()
        .unwrap_or_else(|| format!("java ({})", row.pid));
        let measured = |pick: fn(&crate::perfdata::Reading) -> Signal| {
            json!(fresh.and_then(|r| pick(r).value()))
        };
        let state = |pick: fn(&crate::perfdata::Reading) -> Signal| {
            Value::from(fresh.map_or("Unavailable", |r| signal_name(pick(r))))
        };
        let started = self.boot_seconds.map(|boot| {
            boot * 1000 + row.start_ticks.saturating_mul(1000) / self.clock_ticks.max(1)
        });
        let last = row
            .last_read
            .and_then(|(at, wall)| Some((now.checked_sub(at)?, wall)));
        let rates = match row.baseline.filter(|_| fresh.is_some()) {
            None => "Unavailable",
            Some(true) => "Baseline",
            Some(false) => "Incremental",
        };
        let contexts = (current && !row.contexts.is_empty()).then_some(&row.contexts);
        vec![
            workload.into(),
            row.pid.into(),
            status.into(),
            measured(|r| r.heap_used_bytes),
            json!(row.rss_bytes.filter(|_| current)),
            measured(|r| r.live_threads),
            json!(started),
            json!(row.key),
            admission_name(row.admission).into(),
            read.into(),
            json!(last.map(|(age, _)| u64::try_from(age.as_millis()).unwrap_or(u64::MAX))),
            json!(last.map(|(_, wall)| wall)),
            match row.progress {
                Progress::Unknown => "Unknown",
                Progress::Advancing => "Advancing",
                Progress::Repeated => "Repeated",
                Progress::Stalled => "Stalled",
            }
            .into(),
            state(|r| r.heap_used_bytes),
            state(|r| r.young_collections),
            state(|r| r.full_collections),
            state(|r| r.g1_concurrent_phases),
            state(|r| r.live_threads),
            state(|r| r.loaded_classes),
            rates.into(),
            json!(contexts),
        ]
    }
}
