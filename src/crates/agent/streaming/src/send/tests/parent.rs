// SPDX-License-Identifier: GPL-3.0-or-later
//! A parent that asks for history like the C one, keeps all samples, and writes down every breach of the protocol.

use std::{
    collections::{BTreeMap, HashMap},
    io::{self, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
    time::Duration,
};

use nd_base::Seconds;
use nd_plugin_proto::parent::HistoryRequest;
use nd_plugin_proto::{Command, Event, LineBuffer, Parser, Repertoire, write};
use nd_stream_proto::{Capabilities, compression::StreamDecoder, handshake::accept_reply};
use parking_lot::Mutex;
use rustls::{ServerConfig, ServerConnection, StreamOwned};

use super::child::Samples;

/// How much history one answer has.
const STEP: Seconds = 600;

#[derive(Default)]
pub struct KnownChart {
    pub dimensions: HashMap<String, Samples>,
    /// Defined in this session.
    defined: HashMap<String, ()>,
    last: Seconds,
    pub is_live: bool,
    is_asking: bool,
    pub is_obsolete: bool,
    /// `SET` lines, of parents that interpolate.
    pub collected: usize,
}

#[derive(Default)]
pub struct Seen {
    pub charts: BTreeMap<String, KnownChart>,
    pub breaches: Vec<String>,
    pub requests: Vec<String>,
    /// Lines about the host, and results of functions with their bodies.
    pub lines: Vec<String>,
    pub to_child: Option<TcpStream>,
}

pub struct Parent {
    pub address: SocketAddr,
    pub seen: Arc<Mutex<Seen>>,
    pub capabilities: Arc<Mutex<Capabilities>>,
    /// The connection is cut after so many bytes.
    pub budget: Arc<AtomicI64>,
    /// It does not read.
    pub is_stuck: Arc<AtomicBool>,
    /// The body of the answer to a probe.
    pub info: Arc<Mutex<String>>,
    /// Instead of taking a child.
    pub refusal: Arc<Mutex<Option<String>>>,
    /// It reads one connection to its end before the next.
    turn: Arc<Mutex<()>>,
}

pub fn info(host_id: &str, last_time: Seconds, ingest_type: &str, ingest_status: &str) -> String {
    format!(
        r#"{{"version":1,"status":200,"host_id":"{host_id}","nodes":1,"receivers":0,"nonce":1,"db_status":"online","db_liveness":"stale","ingest_type":"{ingest_type}","ingest_status":"{ingest_status}","first_time_s":1,"last_time_s":{last_time}}}"#
    )
}

impl Parent {
    pub fn new() -> Self {
        Self::with_tls(None)
    }
    pub fn with_tls(tls: Option<Arc<ServerConfig>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let parent = Self {
            address: listener.local_addr().unwrap(),
            seen: Arc::default(),
            capabilities: Arc::new(Mutex::new(Capabilities::ours(Capabilities::empty()))),
            budget: Arc::new(AtomicI64::new(i64::MAX)),
            is_stuck: Arc::default(),
            info: Arc::new(Mutex::new(info(
                "99999999-9999-9999-9999-999999999999",
                0,
                "archived",
                "archived",
            ))),
            refusal: Arc::default(),
            turn: Arc::default(),
        };
        let shared = parent.share();
        std::thread::spawn(move || {
            for socket in listener.incoming().flatten() {
                let shared = shared.share();
                let tls = tls.clone();
                std::thread::spawn(move || match tls {
                    None => shared.answer(socket),
                    Some(tls) => {
                        let connection = ServerConnection::new(tls).unwrap();
                        shared.answer(StreamOwned::new(connection, socket));
                    }
                });
            }
        });
        parent
    }
    pub fn share(&self) -> Self {
        Self {
            address: self.address,
            seen: self.seen.clone(),
            capabilities: self.capabilities.clone(),
            budget: self.budget.clone(),
            is_stuck: self.is_stuck.clone(),
            info: self.info.clone(),
            refusal: self.refusal.clone(),
            turn: self.turn.clone(),
        }
    }
    pub fn text(&self) -> String {
        self.address.to_string()
    }
    pub fn send(&self, text: &[u8]) {
        let mut socket = self
            .seen
            .lock()
            .to_child
            .as_ref()
            .unwrap()
            .try_clone()
            .unwrap();
        socket.write_all(text).unwrap();
    }

    /// `S` is a socket, or TLS over one.
    pub fn answer<S>(&self, mut socket: S)
    where
        S: Read + Write + MaybeClone,
    {
        let mut request = Vec::new();
        while !request.windows(4).any(|end| end == b"\r\n\r\n") {
            let mut byte = [0; 1024];
            match socket.read(&mut byte) {
                Ok(length) if length > 0 => request.extend_from_slice(&byte[..length]),
                _ => return,
            }
        }
        let request = String::from_utf8(request).unwrap();
        let is_probe = request.starts_with("GET /api/v3/stream_info?");
        self.seen.lock().requests.push(request);
        if is_probe {
            let body = self.info.lock().clone();
            let length = body.len();
            let _ = write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n{body}"
            );
            return;
        }
        if let Some(refusal) = &*self.refusal.lock() {
            let _ = socket.write_all(refusal.as_bytes());
            return;
        }
        let _turn = self.turn.lock();
        let capabilities = *self.capabilities.lock();
        {
            let mut seen = self.seen.lock();
            seen.to_child = socket.maybe_clone();
            for chart in seen.charts.values_mut() {
                chart.defined.clear();
                chart.is_live = false;
                chart.is_asking = false;
            }
        }
        let _ = socket.write_all(accept_reply(capabilities).as_bytes());
        // The bits of our version of the capabilities are those the child negotiates, but for its compressions.
        let _ = self.receive(&mut socket, capabilities);
        self.seen.lock().to_child = None;
    }

    fn receive(
        &self,
        socket: &mut (impl Read + Write),
        capabilities: Capabilities,
    ) -> io::Result<()> {
        let mut session = Session {
            chart: String::new(),
            point: (0, 0),
            row: Vec::new(),
            lines: LineBuffer::new(),
            parser: Parser::new(Repertoire::Streaming),
        };
        let mut decoder = StreamDecoder::new(capabilities).unwrap();
        let mut plain = vec![0; 65536];
        loop {
            while self.is_stuck.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(1));
            }
            let mut answers = Vec::new();
            let length = match &mut decoder {
                Some(decoder) => {
                    let length = socket.read(decoder.spare())?;
                    decoder.filled(length);
                    while let Some(text) = decoder.next_message().unwrap() {
                        session.take(text, &mut self.seen.lock(), &mut answers);
                    }
                    length
                }
                None => {
                    let length = socket.read(&mut plain)?;
                    session.take(&plain[..length], &mut self.seen.lock(), &mut answers);
                    length
                }
            };
            let left = self.budget.fetch_sub(length as i64, Ordering::Relaxed);
            if length == 0 || left < length as i64 {
                return Ok(());
            }
            socket.write_all(&answers)?;
        }
    }
}

pub trait MaybeClone {
    fn maybe_clone(&self) -> Option<TcpStream>;
}
impl MaybeClone for TcpStream {
    fn maybe_clone(&self) -> Option<TcpStream> {
        self.try_clone().ok()
    }
}

impl MaybeClone for StreamOwned<ServerConnection, TcpStream> {
    fn maybe_clone(&self) -> Option<TcpStream> {
        None
    }
}

struct Session {
    chart: String,
    point: (Seconds, Seconds),
    /// The values of the point. They count when all of them arrived.
    row: Vec<(String, f64)>,
    lines: LineBuffer,
    parser: Parser,
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

impl Session {
    fn take(&mut self, mut input: &[u8], seen: &mut Seen, answers: &mut Vec<u8>) {
        let mut lines = std::mem::take(&mut self.lines);
        while let Some(line) = lines.next_line(&mut input).unwrap() {
            match self.parser.parse(line) {
                Ok(Some(Event::Command(command))) => {
                    let as_text = text(line);
                    self.command(command, &as_text, seen, answers);
                }
                Ok(Some(Event::Body(body))) => {
                    let payload = text(&body.data);
                    seen.lines.push(format!("{:?} {payload}", body.kind));
                }
                Ok(None) => {}
                Err(error) => seen.breaches.push(format!("{error}: {}", text(line))),
            }
        }
        self.lines = lines;
    }

    fn command(
        &mut self,
        command: Command<'_>,
        line: &str,
        seen: &mut Seen,
        answers: &mut Vec<u8>,
    ) {
        if matches!(
            command,
            Command::ReplayBegin(_) | Command::ReplayEnd(_) | Command::End2
        ) {
            self.end_row(seen);
        }
        let breaches = &mut seen.breaches;
        let charts = &mut seen.charts;
        let mut breach = |what: &str| breaches.push(format!("{what}: {line}"));
        match command {
            Command::Chart(chart) => {
                self.chart = format!("{}.{}", text(chart.kind), text(chart.id));
                let known = charts.entry(self.chart.clone()).or_default();
                known.is_obsolete = chart.options.is_some_and(|options| options.obsolete);
            }
            Command::Dimension(dimension) => {
                let chart = charts.get_mut(&self.chart).unwrap();
                chart.defined.insert(text(dimension.id), ());
            }
            Command::ChartDefinitionEnd(end) => {
                let chart = charts.get_mut(&self.chart).unwrap();
                if !chart.is_asking {
                    chart.is_live = false;
                    chart.is_asking = true;
                    ask(&self.chart, chart, end.first_entry, end.last_entry, answers);
                }
            }
            Command::ReplayBegin(begin) => {
                if let Some(id) = begin.id {
                    self.chart = text(id);
                }
                if let Some((start, end)) = begin.window {
                    if start >= end {
                        breach("a point without a duration");
                    }
                    self.point = (start, end);
                }
            }
            Command::ReplaySet(set) => {
                let value = set.value.as_f64();
                let id = text(set.dimension.unwrap());
                let chart = charts.get_mut(&self.chart).unwrap();
                if !chart.is_asking {
                    breach("history that was not asked for");
                }
                if !chart.defined.contains_key(&id) {
                    breach("history of an unknown dimension");
                }
                self.row.push((id, value));
            }
            Command::ReplayEnd(end) => {
                let Some(chart) = charts.get_mut(&self.chart) else {
                    return breach("the end of an unknown chart");
                };
                if end.start_streaming {
                    chart.is_asking = false;
                    chart.is_live = true;
                } else {
                    chart.last = chart.last.max(end.last_requested);
                    ask(&self.chart, chart, end.first_entry, end.last_entry, answers);
                }
            }
            Command::Begin2(begin) => {
                self.chart = text(begin.id);
                let end = begin.end_time.as_u64().cast_signed();
                self.point = (0, end);
                match charts.get(&self.chart) {
                    Some(chart) if chart.is_live => {}
                    Some(_) => breach("a live point before the history"),
                    None => breach("a point of an unknown chart"),
                }
            }
            Command::Set2(set) => {
                let id = text(set.dimension);
                let value = set
                    .value
                    .map_or_else(|| set.collected.as_i64() as f64, |value| value.as_f64());
                let Some(chart) = charts.get_mut(&self.chart) else {
                    return;
                };
                if !chart.defined.contains_key(&id) {
                    breach("a point of an unknown dimension");
                }
                self.row.push((id, value));
            }
            Command::Begin(begin) => self.chart = text(begin.id.unwrap()),
            Command::Set(_) => match charts.get_mut(&self.chart) {
                Some(chart) => chart.collected += 1,
                None => breach("a sample of an unknown chart"),
            },
            Command::End2
            | Command::End(_)
            | Command::ReplayDimensionState(_)
            | Command::ReplayChartState(_)
            | Command::ChartLabel(_)
            | Command::ChartLabelCommit => {}
            _ => seen.lines.push(line.trim_end().to_string()),
        }
    }

    fn end_row(&mut self, seen: &mut Seen) {
        let time = self.point.1;
        let Some(chart) = seen.charts.get_mut(&self.chart) else {
            return;
        };
        for (id, value) in self.row.drain(..) {
            let samples = chart.dimensions.entry(id.clone()).or_default();
            if samples.insert(time, value).is_some() {
                let what = format!("a point twice: {} {id} {time}", self.chart);
                seen.breaches.push(what);
            }
            chart.last = chart.last.max(time);
        }
    }
}

fn ask(id: &str, chart: &KnownChart, first: Seconds, last: Seconds, out: &mut Vec<u8>) {
    // like C, which asks for nothing when it has all that was there at the definition
    if last == 0 || chart.last >= last {
        return write::replay_chart(out, id.as_bytes(), HistoryRequest::GoLive);
    }
    let after = if chart.last == 0 { first } else { chart.last };
    let before = last.min(after + STEP);
    let history = HistoryRequest::Range {
        after,
        before,
        then_live: before >= last,
    };
    write::replay_chart(out, id.as_bytes(), history);
}
