// SPDX-License-Identifier: GPL-3.0-or-later
//! The trace of a test, see `tests/health-engine/README.md`: a line of JSON for all that the engine reads and decides. The player of
//! the scenario is `src/health/health-trace.c`. Nothing is written unless it has opened a trace.
//!
//! The trace of the C engine is the yardstick, so a line has to be the same to the byte.

use std::collections::{BTreeMap, HashSet};
use std::ffi::CStr;
use std::fs::File;
use std::io::Write as _;
use std::sync::Mutex;

use netdata_agent::sql::Statement;
use netdata_agent::{ChartRef, LookupAnswer, RRDHOST, RRDSET, Reading, value_in_words};
use netdata_health_engine::check;
use netdata_health_engine::configuration::Identified;
use netdata_health_engine::definition::uuid;
use netdata_health_engine::engine::{ChartId, Node as _, Part, Resolved, Status};
use netdata_health_engine::files;
use netdata_health_engine::log::Entry;
use netdata_health_engine::message::Command;
use netdata_health_engine::pattern::Label;

use crate::answers::charts::List;
use crate::entry::{Host, Pinned, clock, lock};
use crate::interface as c;
use crate::node::{Agent, chart_id, shown_chart_of};
use crate::page::OK;
use crate::shown::Picture;
use crate::{configuration, settings, silencers};

/// The numbers of the alerts and entries of each further node start here: in the Agent those of a node start from the clock.
const NUMBERS_PER_NODE: u32 = 1_000_000;

/// Those of the first node. The clock is later than this. Fixed, so that a run after a restart knows the numbers of the run before.
const FIRST_ID: u32 = 1_000_000_000;

static FILE: Mutex<Option<File>> = Mutex::new(None);

/// Whoever has this may also hold the lock of the configuration, that of an engine or that of the rules of `alerts.d`, but takes none
/// of these. It may take those of the log, of the shown alerts and of `FILE`, which comes last.
static SEEN: Mutex<Seen> = Mutex::new(Seen {
    directory: Vec::new(),
    file: Vec::new(),
    has_same_numbers: false,
    nodes: Vec::new(),
    charts: Vec::new(),
    first_rule_alert: None,
});

/// What the trace knows of the run. Whoever has it locked calls nothing that writes to the trace on its own.
struct Seen {
    directory: Vec<u8>,
    /// The path of the alert file that was read last.
    file: Vec<u8>,
    /// The numbers of all nodes begin at the same one.
    has_same_numbers: bool,
    /// The first one is the Agent itself.
    nodes: Vec<Node>,
    /// `None` after a chart was freed.
    charts: Vec<Option<Chart>>,
    /// Their numbers start from a random one.
    first_rule_alert: Option<u32>,
}

struct Node {
    /// Null after it was freed.
    host: *mut RRDHOST,
    engine: *const c::Engine,
    name: Vec<u8>,
    /// As they were in the last record of each.
    alerts: BTreeMap<i64, Alert>,
    counts: [u32; 5],
}

struct Alert {
    fields: Vec<(&'static str, Value)>,
    /// The event that its readers are told about, and the number of its entry, -1 for none.
    event: u64,
    entry: i64,
}

struct Chart {
    chart: *mut RRDSET,
    node: usize,
    dimensions: usize,
    /// As in the last record of each kind. That of a context is at its first chart.
    context: Vec<u8>,
    data: Vec<Value>,
    alerts: Vec<u8>,
}

// SAFETY: hosts and charts may be used on any thread.
unsafe impl Send for Node {}
// SAFETY: the same.
unsafe impl Send for Chart {}

enum Value {
    Integer(i64),
    Real(f64),
    Text(Vec<u8>),
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Integer(a), Self::Integer(b)) => a == b,
            (Self::Text(a), Self::Text(b)) => a == b,
            (Self::Real(a), Self::Real(b)) => {
                a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan())
            }
            _ => false,
        }
    }
}

/// A line of the trace.
pub struct Record {
    text: Vec<u8>,
}

impl Record {
    /// `None` if nobody wants a trace.
    #[must_use]
    pub fn new(kind: &str) -> Option<Self> {
        lock(&FILE).is_some().then(|| Self {
            text: format!("{{\"r\":\"{kind}\"").into(),
        })
    }

    fn key(&mut self, key: &str) {
        self.text.extend(format!(",\"{key}\":").as_bytes());
    }

    /// Up to a NUL, which ends a text for C.
    pub fn text(&mut self, key: &str, text: impl AsRef<[u8]>) {
        let text = text.as_ref().split(|byte| *byte == 0).next();
        self.whole_text(key, text.unwrap_or_default());
    }

    fn whole_text(&mut self, key: &str, text: &[u8]) {
        self.key(key);
        write_text(&mut self.text, text);
    }

    pub fn integer(&mut self, key: &str, number: impl Into<i64>) {
        self.key(key);
        self.text.extend(number.into().to_string().as_bytes());
    }

    pub fn real(&mut self, key: &str, number: impl Into<f64>) {
        self.key(key);
        write_real(&mut self.text, number.into());
    }

    fn value(&mut self, key: &str, value: &Value) {
        match value {
            Value::Integer(number) => self.integer(key, *number),
            Value::Real(number) => self.real(key, *number),
            Value::Text(text) => self.text(key, text),
        }
    }

    /// `json` is written as it is.
    pub(crate) fn json(&mut self, key: &str, json: &[u8]) {
        self.key(key);
        self.text.extend(json);
    }

    fn labels(&mut self, mut labels: Vec<Label>) {
        // their order in memory changes from run to run, and the engine does not depend on it
        labels.sort();
        self.list("labels", b"{}", &labels, |text, (name, value)| {
            write_text(text, name);
            text.push(b':');
            write_text(text, value);
        });
    }

    fn list<T>(
        &mut self,
        key: &str,
        [open, close]: &[u8; 2],
        items: &[T],
        write: impl Fn(&mut Vec<u8>, &T),
    ) {
        self.key(key);
        self.text.push(*open);
        for (at, item) in items.iter().enumerate() {
            if at > 0 {
                self.text.push(b',');
            }
            write(&mut self.text, item);
        }
        self.text.push(*close);
    }

    pub fn end(mut self) {
        self.text.extend(b"}\n");
        if let Some(file) = &mut *lock(&FILE) {
            // at once: a scenario can have the Agent crash
            file.write_all(&self.text).expect("the trace is written");
        }
    }
}

/// The bytes of the character that a text begins with. `None` if they are none that JSON has, or one that stands for a byte.
fn character(text: &[u8]) -> Option<usize> {
    let length = match text[0] {
        0..0x80 => return Some(1),
        0x80..0xe0 => 2,
        0xe0..0xf0 => 3,
        _ => 4,
    };
    let character = str::from_utf8(text.get(..length)?).ok()?;
    let is_ours = |one| matches!(one, '\u{f780}'..='\u{f7ff}' | '\u{fffe}'..='\u{ffff}');
    (!character.contains(is_ours)).then_some(length)
}

/// JSON is UTF-8, and an alert file may be anything: a byte B that does not fit is written as the character U+F700 + B.
fn write_text(to: &mut Vec<u8>, mut text: &[u8]) {
    to.push(b'"');
    while !text.is_empty() {
        let length = character(text);
        let (piece, rest) = text.split_at(length.unwrap_or(1));
        match piece[0] {
            byte if length.is_none() => to.extend(format!("\\uf7{byte:02x}").as_bytes()),
            b'\n' => to.extend(b"\\n"),
            b'\r' => to.extend(b"\\r"),
            b'\t' => to.extend(b"\\t"),
            0x08 => to.extend(b"\\b"),
            0x0c => to.extend(b"\\f"),
            byte @ 0..b' ' => to.extend(format!("\\u{byte:04X}").as_bytes()),
            byte @ (b'\\' | b'"') => to.extend([b'\\', byte]),
            _ => to.extend(piece),
        }
        text = rest;
    }
    to.push(b'"');
}

fn write_real(to: &mut Vec<u8>, number: f64) {
    if number.is_nan() {
        to.extend(b"\"nan\"");
    } else if number.is_infinite() {
        to.extend(if number > 0.0 {
            &b"\"inf\""[..]
        } else {
            b"\"-inf\""
        });
    } else {
        to.extend(seventeen_digits(number).as_bytes());
    }
}

/// As `%.17g` in C.
fn seventeen_digits(number: f64) -> String {
    let text = format!("{number:.16e}");
    let (digits, exponent) = text.split_once('e').unwrap_or((&text, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let without_zeros = |text: &str| match text.contains('.') {
        true => text.trim_end_matches('0').trim_end_matches('.').to_owned(),
        false => text.to_owned(),
    };
    if (-4..17).contains(&exponent) {
        let decimals = (16 - exponent) as usize;
        return without_zeros(&format!("{number:.decimals$}"));
    }
    let sign = if exponent < 0 { '-' } else { '+' };
    format!(
        "{}e{sign}{:02}",
        without_zeros(digits),
        exponent.unsigned_abs()
    )
}

/// Begins the file. Returns false if it cannot be written.
pub(crate) fn open(directory: &[u8], has_same_numbers: bool) -> bool {
    let path = [directory, b"/trace.jsonl"].concat();
    let Ok(file) = File::create(files::as_path(&path)) else {
        return false;
    };
    let mut seen = lock(&SEEN);
    seen.directory = directory.into();
    seen.has_same_numbers = has_same_numbers;
    *lock(&FILE) = Some(file);
    true
}

/// Without the last record, a trace that was cut off would look like a shorter one.
pub(crate) fn close() {
    if let Some(record) = Record::new("end") {
        record.end();
    }
    *lock(&FILE) = None;
}

// What has a number.

impl Seen {
    fn first_number(&self, node: usize) -> u32 {
        if self.has_same_numbers {
            0
        } else {
            node as u32 * NUMBERS_PER_NODE
        }
    }

    fn node(&self, host: &netdata_agent::Host) -> usize {
        let place = self
            .nodes
            .iter()
            .position(|node| node.host == host.as_ptr());
        place.expect("the scenario has the node")
    }

    /// -1 for one that the scenario does not have.
    fn chart(&self, chart: ChartId) -> i64 {
        let is_this = |other: &Option<Chart>| {
            let other = other.as_ref();
            // SAFETY: the player says when a chart is gone.
            other.is_some_and(|other| chart_id(unsafe { other.get() }) == chart)
        };
        let place = self.charts.iter().position(is_this);
        place.map_or(-1, |place| place as i64)
    }

    /// Only if it is not the first one.
    fn write_node(&self, record: &mut Record, node: usize) {
        if node > 0 {
            record.text("node", &self.nodes[node].name);
        }
    }
}

fn alert_number(id: u32) -> u32 {
    match id.checked_sub(c::FIRST_OF_ALERTS_D) {
        // from an Agent that went on with the numbers of the alerts of `alerts.d`
        Some(number) if number > 0 => NUMBERS_PER_NODE / 100 + number,
        _ => id.wrapping_sub(FIRST_ID),
    }
}

fn entry_number(id: u32) -> u32 {
    id.wrapping_sub(FIRST_ID)
}

// What the engine reads.

pub(crate) fn file(path: &[u8], text: &[u8]) {
    if let Some(mut record) = Record::new("file") {
        record.text("name", name_of_file(path));
        record.whole_text("text", text);
        record.end();
        lock(&SEEN).file = path.into();
    }
}

fn name_of_file(path: &[u8]) -> &[u8] {
    path.rsplit(|byte| *byte == b'/').next().unwrap_or_default()
}

/// Something is wrong with a file. The directory is another one in each run, so the name of a file that was read takes the place of
/// its path.
pub(crate) fn problem(text: &[u8]) {
    if let Some(mut record) = Record::new("problem") {
        let path = &lock(&SEEN).file;
        let place = text
            .windows(path.len().max(1))
            .position(|part| part == path);
        let text = place.map_or(text.to_vec(), |place| {
            let rest = &text[place + path.len()..];
            [&text[..place], name_of_file(path), rest].concat()
        });
        record.text("text", text);
        record.end();
    }
}

/// A rule as it was read, before the defaults are filled in.
pub(crate) fn rule(rule: &Identified) {
    if let Some(mut record) = Record::new("config") {
        write_line(&mut record, rule);
        let definition = &rule.definition;
        record.text("hash", uuid(rule.hash));
        record.text("text", definition.json());
        // what the text does not say, or not with all digits
        record.integer("options", definition.lookup.options.0 as i64);
        record.real("operand", definition.lookup.operand);
        record.real("multiplier", definition.rule.delay.multiplier);
        record.end();
    }
}

pub(crate) fn refused_rule(rule: &Identified, why: &str) {
    if let Some(mut record) = Record::new("rejected") {
        write_line(&mut record, rule);
        record.text("name", &rule.definition.rule.name);
        record.text("why", why);
        record.end();
    }
}

/// A rule of the dashboard has none.
fn write_line(record: &mut Record, rule: &Identified) {
    if rule.definition.line > 0 {
        record.integer("line", rule.definition.line as i64);
    }
}

pub(crate) fn settings(is_restart: bool) {
    if let Some(mut record) = Record::new("settings") {
        let settings = settings::get();
        record.integer("run_at_least_every", settings.round_every);
        record.integer("postpone_after_suspend", settings.pause_after_sleep);
        record.integer("repeat_warning", settings.repeat_warning);
        record.integer("repeat_critical", settings.repeat_critical);
        record.text("enabled_alarms", settings::enabled_alerts());
        record.text("exec", settings::script());
        record.text("recipient", settings::recipient());
        record.integer("use_summary", settings.is_summary_used);
        if is_restart {
            // the log has entries of the run before
            record.integer("restart", 1);
        }
        record.json("silencers", &in_one_line(&silencers::in_use().to_json()));
        record.end();
    }
}

/// Without the space between the parts, and with the escapes of json-c, which wrote it for the C engine.
fn in_one_line(json: &[u8]) -> Vec<u8> {
    let (mut is_in_text, mut is_escaped, mut digits) = (false, false, 0_u8);
    let mut line = Vec::with_capacity(json.len());
    for &byte in json {
        if !is_in_text && byte.is_ascii_whitespace() {
            continue;
        }
        if is_in_text && byte == b'/' {
            line.push(b'\\');
        }
        line.push(if digits > 0 {
            byte.to_ascii_lowercase()
        } else {
            byte
        });
        digits = match (is_escaped, byte) {
            (true, b'u') => 4,
            _ => digits.saturating_sub(1),
        };
        is_in_text ^= byte == b'"' && !is_escaped;
        is_escaped = byte == b'\\' && !is_escaped;
    }
    line
}

/// The rules in use.
pub(crate) fn rules() {
    let Some(record) = Record::new("rules") else {
        return;
    };
    record.end();
    configuration::each_rule(|rule| {
        if let Some(mut record) = Record::new("rule") {
            let of = &rule.definition.rule;
            record.text("name", &of.name);
            record.text("kind", if of.template { "template" } else { "alarm" });
            record.text("on", &of.on);
            record.text("hash", uuid(rule.hash));
            record.end();
        }
    });
}

/// A node is new, is back, or has other labels.
///
/// # Safety
/// The host is valid until `node_gone`, and the engine is its own.
pub(crate) unsafe fn node(number: usize, host: *mut RRDHOST, engine: *const c::Engine) {
    // SAFETY: the caller promises it.
    let (kept, of) = unsafe { (netdata_agent::Host::lent(host), &(*engine).host) };
    // SAFETY: the same.
    let agent = Agent::new(unsafe { Pinned::new(&kept, of) });
    let name = agent.host();
    if let Some(mut record) = Record::new("host") {
        record.text("name", &name);
        record.labels(agent.host_labels());
        record.end();
    }

    let mut seen = lock(&SEEN);
    match seen.nodes.get_mut(number) {
        Some(known) => (known.host, known.engine, known.name) = (host, engine, name),
        None => seen.nodes.push(Node {
            host,
            engine,
            name,
            alerts: BTreeMap::new(),
            counts: [0; 5],
        }),
    }
}

pub(crate) fn node_gone(number: usize) {
    let mut seen = lock(&SEEN);
    let node = &mut seen.nodes[number];
    node.host = std::ptr::null_mut();
    node.alerts.clear();
    if let Some(mut record) = Record::new("gone_node") {
        record.text("node", &node.name);
        record.end();
    }
}

/// A chart is new, or has changed. `dimensions` are their ids and names.
///
/// # Safety
/// The chart is one of the node, and valid until `chart_gone`, which is longer than its type says.
pub(crate) unsafe fn chart(
    number: usize,
    node: usize,
    chart: ChartRef<'_>,
    dimensions: &[(&[u8], &[u8])],
) {
    let mut seen = lock(&SEEN);
    if let Some(mut record) = Record::new("chart") {
        // SAFETY: the node has a chart, so it is not freed.
        let host = unsafe { seen.nodes[node].host() };
        // SAFETY: the same.
        let agent = unsafe { seen.nodes[node].agent(&host) };
        let id = chart_id(chart);
        let (texts, state) = (agent.chart(id), agent.collection(id));
        record.integer("c", number as i64);
        seen.write_node(&mut record, node);
        record.text("id", texts.id);
        record.text("name", texts.name);
        record.text("context", texts.context);
        record.text("family", texts.family);
        record.text("units", chart.texts().units.as_bytes());
        record.integer("every", state.every);
        record.integer("labels_version", state.labels_version);
        record.labels(agent.labels(id));
        record.list("dims", b"[]", dimensions, |text, (id, name)| {
            text.push(b'[');
            write_text(text, id);
            text.push(b',');
            write_text(text, name);
            text.push(b']');
        });
        record.end();
    }

    if number == seen.charts.len() {
        seen.charts.push(Some(Chart {
            chart: chart.as_ptr(),
            node,
            dimensions: dimensions.len(),
            context: Vec::new(),
            data: Vec::new(),
            alerts: Vec::new(),
        }));
    }
}

pub(crate) fn chart_gone(number: usize) {
    lock(&SEEN).charts[number] = None;
}

impl Node {
    /// Safety: the host is not freed as long as somebody has the result.
    unsafe fn host(&self) -> netdata_agent::Host {
        // SAFETY: the caller promises it.
        unsafe { netdata_agent::Host::lent(self.host) }
    }

    /// Safety: `host` is its own, and the engine lives as long.
    unsafe fn agent<'a>(&self, host: &'a netdata_agent::Host) -> Agent<'a> {
        // SAFETY: the caller promises it.
        Agent::new(unsafe { Pinned::new(host, &(*self.engine).host) })
    }

    /// `None` if it is freed. Safety: the same, unless `node_gone` said so.
    unsafe fn of(&self) -> Option<&Host> {
        // SAFETY: the engine lives as long as the host.
        (!self.host.is_null()).then(|| unsafe { &(*self.engine).host })
    }
}

impl Chart {
    /// Safety: the chart is not freed during `'a`.
    unsafe fn get<'a>(&self) -> ChartRef<'a> {
        // SAFETY: the caller promises it.
        unsafe { ChartRef::from_ptr(self.chart) }
    }
}

/// The state of the charts that the coming pass will see. Nothing else changes it during the pass.
pub(crate) fn data() {
    let seen = &mut *lock(&SEEN);
    let mut contexts = HashSet::new();
    for number in 0..seen.charts.len() {
        let Some(chart) = &seen.charts[number] else {
            continue;
        };
        let node = &seen.nodes[chart.node];
        // SAFETY: the node has a chart, so it is not freed.
        let host = unsafe { node.host() };
        // SAFETY: the same, and the player says when a chart is gone.
        let (agent, id) = unsafe { (node.agent(&host), chart_id(chart.get())) };

        let context = agent.chart(id).context;
        // with its name: the first chart of a context may move to another one
        let line = (contexts.insert((chart.node, context.clone())))
            .then(|| [&context, &b" "[..], &seen.charts_in(&agent, &context)].concat());
        if let Some(line) = &line
            && *line != chart.context
            && let Some(mut record) = Record::new("context")
        {
            seen.write_node(&mut record, chart.node);
            record.text("name", &context);
            let numbers = &line[context.len() + 1..];
            record.json("charts", &[b"[", numbers, b"]"].concat());
            record.end();
        }

        let state = agent.collection(id);
        let (first, last) = agent.stored(id);
        let mut data = vec![
            Value::Integer(state.last),
            Value::Integer(state.samples as i64),
            Value::Integer(first),
            Value::Integer(last),
            Value::Integer(state.obsolete.into()),
        ];
        let numbers = data.len();
        for dimension in 0..chart.dimensions {
            // SAFETY: the player knows the chart, and as many dimensions of it.
            let read = |reading| unsafe { c::nd_health_play_dimension(number, dimension, reading) };
            data.push(Value::Real(read(Reading::Stored)));
            data.push(Value::Real(read(Reading::Collected)));
            data.push(Value::Integer(read(Reading::CollectedAt) as i64));
        }
        if data != chart.data
            && let Some(mut record) = Record::new("data")
        {
            record.integer("c", number as i64);
            for (key, value) in ["collected", "collections", "first", "last"]
                .iter()
                .zip(&data)
            {
                record.value(key, value);
            }
            if state.obsolete {
                record.integer("obsolete", 1);
            }
            let dimensions: Vec<&[Value]> = data[numbers..].chunks(3).collect();
            record.list("dims", b"[]", &dimensions, |text, values| {
                let mut separator = b'[';
                for value in *values {
                    text.push(separator);
                    separator = b',';
                    match value {
                        Value::Real(number) => write_real(text, *number),
                        Value::Integer(number) => text.extend(number.to_string().as_bytes()),
                        Value::Text(_) => unreachable!("a dimension has only numbers"),
                    }
                }
                text.push(b']');
            });
            record.end();
        }

        let chart = seen.charts[number].as_mut().expect("it is there");
        chart.data = data;
        if let Some(line) = line {
            chart.context = line;
        }
    }
}

impl Seen {
    /// The numbers of the charts of a context, in the order in which an expression sees them: that of joining it.
    fn charts_in(&self, agent: &Agent<'_>, context: &[u8]) -> Vec<u8> {
        let mut numbers: Vec<String> = Vec::new();
        agent.charts_in(context, &mut |chart| {
            numbers.push(self.chart(chart).to_string());
        });
        numbers.join(",").into()
    }
}

pub(crate) fn pass(now: i64, has_slept: bool) {
    if let Some(mut record) = Record::new("pass") {
        record.integer("now", now);
        if has_slept {
            record.integer("resumed", 1);
        }
        record.end();
    }
}

pub(crate) fn changed(chart: ChartRef<'_>, is_relabeled: bool) {
    if let Some(mut record) = Record::new("changed") {
        record.integer("c", lock(&SEEN).chart(chart_id(chart)));
        if is_relabeled {
            record.integer("labels", 1);
        }
        record.end();
    }
}

pub(crate) fn lookup(alert: u32, answer: &LookupAnswer) {
    if let Some(mut record) = Record::new("lookup") {
        record.integer("a", alert_number(alert));
        if answer.status != i32::from(OK) {
            record.integer("code", answer.status);
        }
        if answer.is_empty {
            record.integer("null", 1);
        }
        record.real("v", answer.value);
        record.integer("after", answer.after);
        record.integer("before", answer.before);
        record.end();
    }
}

// What the engine decides.

/// Without a value the name stands for nothing.
pub(crate) fn variable(alert: u32, name: &[u8], value: Option<Resolved>) {
    if let Some(mut record) = Record::new("var") {
        record.integer("a", alert_number(alert));
        record.text("name", name);
        if let Some(value) = value {
            record.real("v", value.value);
            record.text("from", value.source);
            record.integer("c", lock(&SEEN).chart(value.chart));
        }
        record.end();
    }
}

/// `error` says why there is no value.
pub(crate) fn expression(alert: u32, part: Part, value: Option<f64>, error: &[u8]) {
    if let Some(mut record) = Record::new("eval") {
        record.integer("a", alert_number(alert));
        let part = match part {
            Part::Calculation => "calc",
            Part::Warning => "warn",
            Part::Critical => "crit",
        };
        record.text("x", part);
        match value {
            Some(value) => record.real("v", value),
            None => record.text("error", error),
        }
        record.end();
    }
}

/// An entry of the log, or a repetition.
pub(crate) fn entry(entry: &Entry) {
    if let Some(mut record) = Record::new("entry") {
        let (event, state) = (&entry.event, entry.now());
        record.integer("e", entry_number(event.number));
        record.integer("a", alert_number(event.alert));
        record.integer("event", event.event);
        if event.old_status == Status::Removed {
            record.text("name", &event.name);
            record.text("chart", &event.chart);
            record.text("hash", uuid(event.hash));
        }
        let units = state.texts.as_deref().map(|texts| &*texts.units);
        let in_words = |value| value_in_words(value, units.unwrap_or_default());
        record.integer("when", event.when);
        record.text("from", event.old_status.name());
        record.text("to", event.status.name());
        record.real("old", event.old_value);
        record.real("new", event.value);
        record.text("old_text", in_words(event.old_value));
        record.text("new_text", in_words(event.value));
        record.integer("delay", event.delay);
        record.integer("delay_until", event.due);
        record.integer("duration", event.duration);
        record.integer("raised_for", event.raised_for);
        if event.replaces != 0 {
            record.integer("replaces", entry_number(event.replaces));
        }
        record.integer("flags", state.flags);
        record.end();
    }
}

/// The engine begins with a host: the log that it starts with, the newest entry first.
pub(crate) fn begin(host: Pinned<'_>) {
    let log = &host.of.log;
    let Some(mut record) = Record::new("begin") else {
        return;
    };
    {
        let seen = lock(&SEEN);
        let node = seen.node(host.host());
        // after a restart it goes on where its log ends
        let first = FIRST_ID + seen.first_number(node);
        log.set_numbers(first, NUMBERS_PER_NODE);
        seen.write_node(&mut record, node);
    }
    record.end();

    for entry in log.entries() {
        if let Some(mut record) = Record::new("loaded") {
            let (event, state) = (&entry.event, entry.now());
            record.integer("e", entry_number(event.number));
            record.integer("a", alert_number(event.alert));
            record.integer("event", event.event);
            record.text("name", &event.name);
            record.text("chart", &event.chart);
            record.integer("when", event.when);
            record.text("from", event.old_status.name());
            record.text("to", event.status.name());
            record.integer("delay_until", event.due);
            record.integer("sent", state.sent_at);
            record.integer("last_repeat", event.last_repeat);
            record.integer("flags", state.flags);
            record.end();
        }
    }
}

/// What the database said about the last message before an entry.
pub(crate) fn last_sent(entry: u32, status: Result<Option<Status>, ()>) {
    if let Some(mut record) = Record::new("last_notified") {
        record.integer("e", entry_number(entry));
        match status {
            Ok(Some(status)) => record.text("status", status.name()),
            Ok(None) => {}
            Err(()) => record.integer("failed", 1),
        }
        record.end();
    }
}

/// What became of the message of an entry.
pub(crate) fn notification(entry: u32, outcome: &str) {
    if let Some(mut record) = Record::new("notify") {
        record.integer("e", entry_number(entry));
        record.text("outcome", outcome);
        record.end();
    }
}

pub(crate) fn message(command: &Command<'_>, is_sent: bool) {
    let outcome = match is_sent {
        true => "sent",
        false => "an argument of the command is too long",
    };
    notification(command.entry, outcome);
    if let Some(mut record) = Record::new("message") {
        record.integer("e", entry_number(command.entry));
        record.text("exec", command.script);
        record.text("to", command.recipient);
        record.text("summary", command.summary);
        record.text("info", command.info);
        record.text("expression", command.expression);
        record.text("error", command.details);
        record.integer("raised_for", command.raised_for);
        record.integer("warning_count", command.warning_count);
        record.integer("critical_count", command.critical_count);
        record.text("warnings", command.warnings);
        record.text("criticals", command.criticals);
        record.end();
        // SAFETY: the name is valid for the call.
        unsafe { c::nd_health_play_told(c::Bytes::of(command.name)) }
    }
}

/// What changed of the alerts of all nodes since the last call.
pub(crate) fn states() {
    let seen = &mut *lock(&SEEN);
    for number in 0..seen.nodes.len() {
        // what is not a number of the node yet
        let shift =
            number as i64 * i64::from(NUMBERS_PER_NODE) - i64::from(seen.first_number(number));
        write_states_of(&mut seen.nodes[number], number, shift);
    }

    // the alerts of each chart, as its readers find them
    for (number, chart) in seen.charts.iter_mut().enumerate() {
        let Some(chart) = chart else {
            continue;
        };
        // SAFETY: the chart is not freed.
        let shown = shown_chart_of(unsafe { chart.get() });
        let mut names = Vec::new();
        if let Some(shown) = shown {
            names.extend(b"linked:");
            for alert in List::of_chart(&shown).alerts() {
                names.push(b' ');
                // SAFETY: the list has the texts.
                names.extend(unsafe { alert.name.get() });
            }
        }
        if names != chart.alerts
            && let Some(mut record) = Record::new("alerts")
        {
            record.integer("c", number as i64);
            record.text("names", &names);
            record.end();
        }
        chart.alerts = names;
    }
}

fn write_states_of(node: &mut Node, number: usize, shift: i64) {
    // SAFETY: the player says when a node is gone.
    let Some(of) = (unsafe { node.of() }) else {
        return;
    };
    let mut now = BTreeMap::new();
    for picture in of.alerts.list() {
        let number = i64::from(alert_number(picture.number)) + shift;
        let old = node.alerts.get(&number);
        let alert = Alert::of(&picture, of, old);
        let is_new = |at: usize| old.is_none_or(|old| old.fields[at].1 != alert.fields[at].1);
        let mut changed = (0..alert.fields.len()).filter(|at| is_new(*at)).peekable();
        if changed.peek().is_some()
            && let Some(mut record) = Record::new("state")
        {
            record.integer("a", number);
            for at in changed {
                let (key, value) = &alert.fields[at];
                record.value(key, value);
            }
            record.end();
        }
        now.insert(number, alert);
    }
    for number in node
        .alerts
        .keys()
        .filter(|number| !now.contains_key(number))
    {
        if let Some(mut record) = Record::new("gone") {
            record.integer("a", *number);
            record.end();
        }
    }

    let counts = of.life.counts().unwrap_or_default();
    let counts = [
        counts.clear,
        counts.warning,
        counts.critical,
        counts.undefined,
        counts.uninitialized,
    ];
    node.alerts = now;
    if counts != node.counts
        && let Some(mut record) = Record::new("counts")
    {
        if number > 0 {
            record.text("node", &node.name);
        }
        let names = ["clear", "warning", "critical", "undefined", "uninitialized"];
        for (name, count) in names.iter().zip(counts) {
            record.integer(name, count);
        }
        record.end();
    }
    node.counts = counts;
}

impl Alert {
    fn of(picture: &Picture, of: &Host, old: Option<&Self>) -> Self {
        let now = picture.now();
        let (state, last) = (&now.state, &now.last);
        let entry = match old {
            // later the log may not have it any more
            Some(old) if old.event == last.global_id => old.entry,
            _ => {
                let entries = of.log.entries();
                let is_last = |event: &&netdata_health_engine::log::Event| {
                    event.global_id == last.global_id && event.transition == last.transition
                };
                let found = entries.iter().map(|entry| &entry.event).find(is_last);
                found.map_or(-1, |event| entry_number(event.number).into())
            }
        };
        let name = |status: i32| Value::Text(Status::name_of(status).into());
        let fields = vec![
            ("status", name(state.status)),
            ("old_status", name(state.old_status)),
            ("value", Value::Real(state.value)),
            ("old_value", Value::Real(state.old_value)),
            ("change_value", Value::Real(state.changed_value)),
            ("change", Value::Integer(state.changed)),
            ("updated", Value::Integer(state.updated)),
            ("next", Value::Integer(state.next)),
            ("after", Value::Integer(state.after)),
            ("before", Value::Integer(state.before)),
            ("delay_until", Value::Integer(state.delay_until)),
            ("delay_up", Value::Integer(state.delay_up.into())),
            ("delay_down", Value::Integer(state.delay_down.into())),
            ("delay_last", Value::Integer(state.last_delay.into())),
            ("last_repeat", Value::Integer(state.last_repeat)),
            ("repeats", Value::Integer(state.repeats.into())),
            ("flags", Value::Integer(state.flags.into())),
            ("transition", Value::Integer(entry)),
            ("summary", Value::Text(picture.summary(&now).into())),
            ("info", Value::Text(picture.info(&now).into())),
        ];
        Self {
            fields,
            event: last.global_id,
            entry,
        }
    }
}

// What a step of the scenario asks for.

/// The entries that are in memory, the newest first, and the rows of the tables.
pub(crate) fn log() {
    let Some(mut record) = Record::new("log") else {
        return;
    };
    record.integer("now", clock());
    record.end();

    // SAFETY: the player says when a node is gone.
    let of = |node| unsafe { Node::of(node) };
    for of in lock(&SEEN).nodes.iter().filter_map(of) {
        for entry in of.log.entries() {
            if let Some(mut record) = Record::new("in_memory") {
                let (event, state) = (&entry.event, entry.now());
                record.integer("e", entry_number(event.number));
                record.integer("a", alert_number(event.alert));
                record.text("status", event.status.name());
                record.integer("when", event.when);
                if state.updated_by != 0 {
                    record.integer("replaced_by", entry_number(state.updated_by));
                }
                record.integer("flags", state.flags);
                record.end();
            }
        }
    }

    saved();
    if let Some(record) = Record::new("log_ends") {
        record.end();
    }
}

/// The Agent ends, and frees its nodes and charts without a word.
pub(crate) fn forget_all() {
    let mut seen = lock(&SEEN);
    seen.nodes.clear();
    seen.charts.clear();
}

/// What the run leaves for the next start: the log as it is in the database.
pub(crate) fn saved() {
    const SAVED: Statement = Statement::new(
        "SELECT unique_id, alarm_id, new_status, when_key, updated_by_id, flags, exec_run_timestamp, exec_code, \
         delay_up_to_timestamp, last_repeat FROM health_log_detail WHERE health_log_id NOT IN \
         (SELECT health_log_id FROM health_log WHERE kind IS 1) ORDER BY unique_id, rowid",
    );

    let is_read = SAVED.run(&[], |row| {
        if let Some(mut record) = Record::new("saved") {
            record.integer("e", entry_number(row.number(0) as u32));
            record.integer("a", alert_number(row.number(1) as u32));
            record.text("status", Status::name_of(row.number(2) as i32));
            record.integer("when", row.number(3));
            if row.number(4) != 0 {
                record.integer("replaced_by", entry_number(row.number(4) as u32));
            }
            let keys = ["flags", "sent", "exit_code", "delay_until", "last_repeat"];
            for (key, column) in keys.iter().zip(5..) {
                record.integer(key, row.number(column));
            }
            record.end();
        }
    });
    assert!(is_read.is_ok(), "the log is read");
}

/// Parses, prints and evaluates an expression that belongs to no alert. `step` is a JSON object with its `text`, `constants` and
/// `values`.
pub(crate) fn write_expression(record: &mut Record, step: &[u8]) {
    match check::play_expression(step) {
        Err(at) => record.integer("at", at as i64),
        Ok(played) => {
            record.text("source", played.source);
            record.text("printed", played.printed);
            if let Some(value) = played.value {
                record.real("v", value);
            }
            record.text("log", played.log);
        }
    }
}

// The alerts of `alerts.d`.

/// The number of one of their alerts, from 0.
#[must_use]
pub fn number_of_rule_alert(alert: u32) -> u32 {
    alert.wrapping_sub(*lock(&SEEN).first_rule_alert.get_or_insert(alert))
}

/// A text that begins with the path of a file, without the directory, which is another one in each run.
#[must_use]
pub fn without_directory(text: &[u8]) -> &[u8] {
    let seen = lock(&SEEN);
    let rest = text.strip_prefix(seen.directory.as_slice());
    rest.and_then(|rest| rest.strip_prefix(b"/"))
        .unwrap_or(text)
}

/// In seconds.
#[must_use]
pub fn now() -> i64 {
    clock()
}

/// How the trace names the node with this GUID. `None` for the Agent itself, whose GUID is another one in each run.
#[must_use]
pub fn name_of_node(guid: &[u8]) -> Option<Vec<u8>> {
    let is_own = lock(&SEEN).nodes.first().is_some_and(|own| {
        // SAFETY: that of the Agent is never freed.
        guid == unsafe { own.host() }.guid()
    });
    // a node that is gone has only that
    (!is_own).then(|| c::node_of(guid).map_or(guid.into(), |node| node.name))
}

thread_local! {
    /// The record that the player writes.
    static PLAYED: std::cell::RefCell<Option<Record>> = const { std::cell::RefCell::new(None) };
}

/// Begins a record of the player.
pub(crate) fn begin_played(kind: &CStr) {
    let record = Record::new(&kind.to_string_lossy());
    let unfinished = PLAYED.with(|played| played.replace(record));
    assert!(unfinished.is_none(), "a record begins inside another one");
}

pub(crate) fn with_played(write: impl FnOnce(&mut Record)) {
    PLAYED.with(|played| played.borrow_mut().as_mut().map(write));
}

pub(crate) fn end_played() {
    if let Some(record) = PLAYED.with(|played| played.borrow_mut().take()) {
        record.end();
    }
}
