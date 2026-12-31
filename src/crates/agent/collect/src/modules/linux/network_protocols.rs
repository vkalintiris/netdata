// SPDX-License-Identifier: GPL-3.0-or-later
//! The Function `network-protocols`: what TCP and UDP do in the network namespace of the host, as of its PID 1.
//!
//! It has no charts. [`register`] offers the Function and samples the counters for it; [`Reader`] and [`reply`] are its two
//! halves.

use std::{
    fs::{self, File, Metadata},
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use nd_functions::{Definition, HostFunctions, Origin, Reply, access_from_name, local, status};
use nd_text::{JsonOptions, JsonWriter};

use super::proc_module;
use crate::{Clock, ModuleDef, Setup, Start};

const NAME: &str = "network-protocols";
const HELP: &str =
    "Linux TCP and UDP statistics for the monitored host network namespace (host PID 1).";

/// One transport. None: not available, or not a thing of this transport. All but `established` are per second.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Row {
    pub received: Option<f64>,
    pub sent: Option<f64>,
    pub errors: Option<f64>,
    pub active: Option<f64>,
    pub established: Option<f64>,
    pub passive: Option<f64>,
    pub reset: Option<f64>,
    pub segments: Option<f64>,
    pub retransmitted: Option<f64>,
    pub no_port: Option<f64>,
}

/// The versions of IP that the numbers cover.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Family {
    #[default]
    Unknown,
    /// IPv6 is known to be off.
    V4,
    Dual,
}

impl Family {
    pub fn name(self) -> &'static str {
        match self {
            Self::Unknown => "Unknown",
            Self::V4 => "IPv4",
            Self::Dual => "IPv4+IPv6",
        }
    }
}

/// The table of one moment.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sample {
    /// Whether there are counters at all.
    pub available: bool,
    pub family: Family,
    /// Of the network, as `net:[4026531840]`; empty when it cannot be seen.
    pub namespace: String,
    pub tcp: Row,
    pub udp: Row,
}

// the places of the counters in `Counters`
const RECEIVED: usize = 0;
const SENT: usize = 1;
const ERRORS: usize = 2;
const ACTIVE: usize = 3;
const ESTABLISHED: usize = 4;
const PASSIVE: usize = 5;
const RESET: usize = 6;
const RETRANSMITTED: usize = 7;
const NO_PORT: usize = 8;
const COUNTERS: usize = 9;

/// Their names in the files of the kernel.
type Names = [(&'static str, usize)];
const TCP: &Names = &[
    ("InSegs", RECEIVED),
    ("OutSegs", SENT),
    ("InErrs", ERRORS),
    ("ActiveOpens", ACTIVE),
    ("CurrEstab", ESTABLISHED),
    ("PassiveOpens", PASSIVE),
    ("EstabResets", RESET),
    ("RetransSegs", RETRANSMITTED),
];
const UDP: &Names = &[
    ("InDatagrams", RECEIVED),
    ("OutDatagrams", SENT),
    ("InErrors", ERRORS),
    ("NoPorts", NO_PORT),
];

#[derive(Clone, Copy, Debug, Default)]
struct Counters {
    values: [Option<u64>; COUNTERS],
    seen: [bool; COUNTERS],
}

impl Counters {
    fn add(&mut self, names: &Names, name: &str, value: &str) {
        let Some(&(_, at)) = names.iter().find(|(known, _)| *known == name) else {
            return;
        };
        let (Some(slot), Some(seen)) = (self.values.get_mut(at), self.seen.get_mut(at)) else {
            return;
        };
        // a counter that is there twice cannot be told which it is
        *slot = if std::mem::replace(seen, true) {
            None
        } else {
            // the kernel prints a negative sum of the CPUs as a huge number
            counter(value).filter(|value| at != ESTABLISHED || *value <= i64::MAX as u64)
        };
    }
    fn get(&self, at: usize) -> Option<u64> {
        self.values.get(at).copied().flatten()
    }
    fn any(&self) -> bool {
        self.values.iter().any(Option::is_some)
    }
    /// The increase since `old`; None when it went back.
    fn delta(&self, old: &Self, at: usize) -> Option<f64> {
        Some(self.get(at)?.checked_sub(old.get(at)?)? as f64)
    }
}

/// Digits only, unlike `parse`, which takes a sign.
fn counter(text: &str) -> Option<u64> {
    text.starts_with(|c: char| c.is_ascii_digit())
        .then(|| text.parse().ok())
        .flatten()
}

/// What tells one file of counters from another: the device and the inode.
type Id = (u64, u64);

fn id(metadata: &Metadata) -> Id {
    (metadata.dev(), metadata.ino())
}

#[derive(Clone, Copy, Debug)]
struct ReadAt {
    id: Id,
    time: Duration,
}

impl ReadAt {
    /// The seconds between two readings of the same file.
    fn since(self, old: Option<Self>) -> Option<f64> {
        let old = old.filter(|old| old.id == self.id)?;
        let elapsed = self.time.saturating_sub(old.time).as_secs_f64();
        (elapsed > 0.0).then_some(elapsed)
    }
}

#[derive(Clone, Debug, Default)]
struct Observation {
    namespace: String,
    v4: Option<ReadAt>,
    v6: Option<ReadAt>,
    family: Family,
    tcp: Counters,
    udp4: Counters,
    udp6: Counters,
}

const MAX_SIZE: u64 = 1024 * 1024;

fn read_file(path: &Path) -> io::Result<(Id, String)> {
    let file = File::open(path)?;
    let id = id(&file.metadata()?);
    let mut text = String::new();
    file.take(MAX_SIZE).read_to_string(&mut text)?;
    Ok((id, text))
}

fn still_is(path: &Path, expected: Id) -> bool {
    fs::metadata(path).is_ok_and(|now| id(&now) == expected)
}

/// `Tcp:` and `Udp:` come as a line of names and a line of values. A transport with other than two lines is left out.
fn parse_snmp(text: &str, tcp: &mut Counters, udp: &mut Counters) {
    for (transport, names, into) in [("Tcp:", TCP, tcp), ("Udp:", UDP, udp)] {
        let mut lines = text
            .lines()
            .filter(|line| line.split_whitespace().next() == Some(transport));
        let (Some(header), Some(values), None) = (lines.next(), lines.next(), lines.next()) else {
            continue;
        };
        if header.split_whitespace().count() != values.split_whitespace().count() {
            continue;
        }
        let pairs = header.split_whitespace().zip(values.split_whitespace());
        for (name, value) in pairs.skip(1) {
            into.add(names, name, value);
        }
    }
}

/// Whether there is something of IPv6 in it.
fn parse_snmp6(text: &str, udp: &mut Counters) -> bool {
    let mut has_ip6 = false;
    for line in text.lines() {
        let mut words = line.split_whitespace();
        let Some(name) = words.next() else {
            continue;
        };
        let value = match (words.next(), words.next()) {
            (Some(value), None) => value,
            _ => "",
        };
        if let Some(name) = name.strip_prefix("Udp6") {
            udp.add(UDP, name, value);
        } else if name == "Ip6InReceives" {
            has_ip6 |= counter(value).is_some();
        }
    }
    has_ip6 || udp.any()
}

/// The sample of the counters, one after the other: rates need two.
pub struct Reader {
    snmp: PathBuf,
    snmp6: PathBuf,
    namespace: PathBuf,
    protocols: PathBuf,
    ipv6_disabled: PathBuf,
    previous: Observation,
}

impl Reader {
    /// `host` is where the `/` of the host is seen; empty for this one.
    pub fn new(host: &Path) -> Self {
        let at = |path: &str| {
            if host.as_os_str().is_empty() {
                PathBuf::from("/").join(path)
            } else {
                host.join(path)
            }
        };
        Self {
            snmp: at("proc/1/net/snmp"),
            snmp6: at("proc/1/net/snmp6"),
            namespace: at("proc/1/ns/net"),
            protocols: at("proc/1/net/protocols"),
            ipv6_disabled: at("sys/module/ipv6/parameters/disable"),
            previous: Observation::default(),
        }
    }

    /// Reads now. `clock` never goes back; it is asked after each file.
    pub fn sample(&mut self, mut clock: impl FnMut() -> Duration) -> Sample {
        let current = self.observe(&mut clock);
        let sample = make_sample(&self.previous, &current);
        self.previous = current;
        sample
    }

    fn observe(&self, clock: &mut impl FnMut() -> Duration) -> Observation {
        let mut observed = Observation::default();
        let Ok((v4, text)) = read_file(&self.snmp) else {
            return observed;
        };
        observed.v4 = Some(ReadAt {
            id: v4,
            time: clock(),
        });
        parse_snmp(&text, &mut observed.tcp, &mut observed.udp4);

        match read_file(&self.snmp6) {
            Ok((v6, text)) => {
                observed.v6 = Some(ReadAt {
                    id: v6,
                    time: clock(),
                });
                if parse_snmp6(&text, &mut observed.udp6) && still_is(&self.snmp6, v6) {
                    observed.family = Family::Dual;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound && self.ipv6_is_off() => {
                observed.family = Family::V4;
            }
            Err(_) => {}
        }
        // only root may see it
        observed.namespace = fs::read_link(&self.namespace)
            .map(|link| link.to_string_lossy().into_owned())
            .unwrap_or_default();

        // PID 1 must still be in the namespace of the first file
        if still_is(&self.snmp, v4) {
            observed
        } else {
            Observation::default()
        }
    }

    fn ipv6_is_off(&self) -> bool {
        match fs::read_to_string(&self.ipv6_disabled) {
            Ok(value) => value.trim().parse::<i32>().is_ok_and(|off| off != 0),
            // without the parameter there may be no module
            Err(error) => error.kind() == io::ErrorKind::NotFound && is_ipv4_only(&self.protocols),
        }
    }
}

/// Linux registers TCPv6 and UDPv6 before it allows sockets of IPv6, also while there are none.
fn is_ipv4_only(protocols: &Path) -> bool {
    // a list that takes more than one read may change between them
    let mut buffer = vec![0; 64 * 1024];
    let whole = File::open(protocols).and_then(|mut file| {
        let size = file.read(&mut buffer)?;
        let rest = file.read(&mut [0; 1])?;
        Ok((rest == 0).then_some(size))
    });
    let Ok(Some(size)) = whole else {
        return false;
    };
    let text = String::from_utf8_lossy(buffer.get(..size).unwrap_or_default());
    let mut lines = text.lines().map(str::split_whitespace);
    let header = lines.next().map(|mut words| (words.next(), words.next()));
    if header != Some((Some("protocol"), Some("size"))) {
        return false;
    }
    let (mut tcp, mut udp) = (false, false);
    for mut words in lines {
        let Some(name) = words.next() else {
            continue;
        };
        if name.ends_with("v6") || words.next().and_then(counter).is_none() {
            return false;
        }
        tcp |= name == "TCP";
        udp |= name == "UDP";
    }
    tcp && udp
}

fn make_sample(old: &Observation, now: &Observation) -> Sample {
    let udp_counts = match now.family {
        Family::Unknown => false,
        Family::V4 => now.udp4.any(),
        Family::Dual => {
            (0..COUNTERS).any(|at| now.udp4.get(at).is_some() && now.udp6.get(at).is_some())
        }
    };
    let mut sample = Sample {
        available: now.tcp.any() || udp_counts,
        family: now.family,
        namespace: now.namespace.clone(),
        ..Sample::default()
    };
    sample.tcp.established = now.tcp.get(ESTABLISHED).map(|value| value as f64);

    let same_namespace =
        old.namespace.is_empty() || now.namespace.is_empty() || old.namespace == now.namespace;
    let Some(elapsed) = now.v4.and_then(|read| read.since(old.v4)) else {
        return sample;
    };
    if !same_namespace {
        return sample;
    }

    // whether IPv6 is off changes what TCP counts
    if (old.family == Family::V4) == (now.family == Family::V4) {
        let rate = |at| now.tcp.delta(&old.tcp, at).map(|delta| delta / elapsed);
        let row = &mut sample.tcp;
        row.received = rate(RECEIVED);
        row.sent = rate(SENT);
        row.errors = rate(ERRORS);
        row.active = rate(ACTIVE);
        row.passive = rate(PASSIVE);
        row.reset = rate(RESET);
        row.retransmitted = rate(RETRANSMITTED);
        row.segments = row.received.zip(row.sent).map(|(r, s)| r + s);
    }

    let udp4 = |at| now.udp4.delta(&old.udp4, at).map(|delta| delta / elapsed);
    let (received, sent, errors, no_port) = match (old.family, now.family) {
        (Family::V4, Family::V4) => (udp4(RECEIVED), udp4(SENT), udp4(ERRORS), udp4(NO_PORT)),
        (Family::Dual, Family::Dual) => {
            // the two files are read at other moments
            let Some(elapsed6) = now.v6.and_then(|read| read.since(old.v6)) else {
                return sample;
            };
            let both = |at| {
                let v6 = now.udp6.delta(&old.udp6, at)? / elapsed6;
                Some(udp4(at)? + v6)
            };
            (both(RECEIVED), both(SENT), both(ERRORS), both(NO_PORT))
        }
        _ => return sample,
    };
    sample.udp = Row {
        received,
        sent,
        errors,
        no_port,
        ..Row::default()
    };
    sample
}

/// A column of numbers: the key, the name, the units, whether it counts whole things, and the value.
type Column = (
    &'static str,
    &'static str,
    &'static str,
    bool,
    fn(&Row) -> Option<f64>,
);

const COLUMNS: [Column; 10] = [
    (
        "Received",
        "Received (Segments/Datagrams)",
        "segments/datagrams/s",
        false,
        |r| r.received,
    ),
    (
        "Sent",
        "Sent (Segments/Datagrams)",
        "segments/datagrams/s",
        false,
        |r| r.sent,
    ),
    ("Errors", "Receive Errors", "errors/s", false, |r| r.errors),
    ("ConnActive", "Active TCP Opens", "opens/s", false, |r| {
        r.active
    }),
    (
        "ConnEstablished",
        "TCP Endpoints in ESTABLISHED or CLOSE_WAIT",
        "connections",
        true,
        |r| r.established,
    ),
    ("ConnPassive", "Passive TCP Opens", "opens/s", false, |r| {
        r.passive
    }),
    (
        "ConnReset",
        "TCP Endpoints Closing Directly from ESTABLISHED or CLOSE_WAIT",
        "resets/s",
        false,
        |r| r.reset,
    ),
    (
        "SegsTotal",
        "Received + Sent TCP Segments",
        "segments/s",
        false,
        |r| r.segments,
    ),
    (
        "SegsRetransmitted",
        "Retransmitted Segments",
        "segments/s",
        false,
        |r| r.retransmitted,
    ),
    (
        "DatagramsNoPort",
        "Datagrams with No Port",
        "datagrams/s",
        false,
        |r| r.no_port,
    ),
];

fn strings(json: &mut JsonWriter, key: &str, values: &[&str]) {
    json.member_add_array(key);
    for value in values {
        json.add_array_item_string(value);
    }
    json.array_close();
}

/// What the dashboard needs to show a column.
struct Field<'a> {
    key: &'a str,
    name: &'a str,
    units: Option<&'a str>,
    kind: &'a str,
    max: Option<f64>,
}

fn field(json: &mut JsonWriter, index: u64, field: &Field<'_>) {
    let text = field.kind == "string";
    json.member_add_object(field.key);
    json.member_add_uint64("index", index);
    json.member_add_boolean("unique_key", index == 0);
    json.member_add_string("name", field.name);
    json.member_add_boolean("visible", true);
    json.member_add_string("type", field.kind);
    json.member_add_string_or_omit("units", field.units);
    json.member_add_string("visualization", "value");
    json.member_add_object("value_options");
    json.member_add_string_or_omit("units", field.units);
    json.member_add_string("transform", if text { "none" } else { "number" });
    json.member_add_uint64("decimal_points", if field.kind == "float" { 3 } else { 0 });
    json.member_add_null("default_value");
    json.object_close();
    if let Some(max) = field.max {
        json.member_add_double("max", max);
    }
    json.member_add_string("sort", if text { "ascending" } else { "descending" });
    json.member_add_boolean("sortable", true);
    json.member_add_boolean("sticky", text);
    json.member_add_string("summary", if text { "count" } else { "max" });
    json.member_add_string("filter", if text { "multiselect" } else { "range" });
    json.member_add_boolean("full_width", false);
    json.member_add_boolean("wrap", false);
    json.member_add_boolean("default_expanded_filter", false);
    json.object_close();
}

fn schema(json: &mut JsonWriter, sample: &Sample) {
    json.member_add_object("columns");
    let texts = [
        ("Transport", "Transport Protocol"),
        ("Family", "IP Protocol Family"),
    ];
    let mut index = 0;
    for (key, name) in texts {
        let text = Field {
            key,
            name,
            units: None,
            kind: "string",
            max: None,
        };
        field(json, index, &text);
        index += 1;
    }
    for (key, name, units, whole, get) in COLUMNS {
        let number = Field {
            key,
            name,
            units: Some(units),
            kind: if whole { "integer" } else { "float" },
            max: get(&sample.tcp)
                .into_iter()
                .chain(get(&sample.udp))
                .reduce(f64::max),
        };
        field(json, index, &number);
        index += 1;
    }
    json.object_close();

    json.member_add_string("default_sort_column", "Received");
    json.member_add_object("charts");
    json.member_add_object("Traffic");
    json.member_add_string("name", "Traffic");
    json.member_add_string("type", "stacked-bar");
    strings(json, "columns", &["Received", "Sent"]);
    json.object_close();
    json.object_close();
    json.member_add_array("default_charts");
    json.add_array_item_array();
    json.add_array_item_string("Traffic");
    json.add_array_item_string("Transport");
    json.array_close();
    json.array_close();
    json.member_add_object("group_by");
    json.member_add_object("Transport");
    json.member_add_string("name", "Transport");
    strings(json, "columns", &["Transport"]);
    json.object_close();
    json.object_close();
}

/// The answer to a call. `info` asks what the Function is, and needs no counters.
pub fn reply(sample: &Sample, info: bool) -> Reply {
    if !info && !sample.available {
        let message = "network-protocols: monitored host protocol counters unavailable";
        return Reply {
            expires: 0,
            ..Reply::error(status::SERVICE_UNAVAILABLE, message)
        };
    }
    let mut json = JsonWriter::new(JsonOptions::MINIFY);
    json.member_add_uint64("v", 3);
    json.member_add_uint64("status", u64::from(status::OK));
    json.member_add_string("type", "table");
    json.member_add_boolean("has_history", false);
    json.member_add_uint64("update_every", 10);
    strings(&mut json, "accepted_params", &[]);
    strings(&mut json, "required_params", &[]);
    if info {
        json.member_add_string("help", HELP);
    } else {
        let namespace = match &*sample.namespace {
            "" => String::new(),
            namespace => format!(" Namespace: {namespace}."),
        };
        json.member_add_string(
            "help",
            format!(
                "{HELP}{namespace} TCP counts segments and UDP counts datagrams. Opens, endpoint states, resets and \
                 segments apply to TCP only. No-port events apply to UDP only. Blank applicable rates need two \
                 comparable counter samples."
            ),
        );
        json.member_add_array("data");
        for (transport, row) in [("TCP", &sample.tcp), ("UDP", &sample.udp)] {
            json.add_array_item_array();
            json.add_array_item_string(transport);
            json.add_array_item_string(sample.family.name());
            for (.., get) in COLUMNS {
                match get(row) {
                    Some(value) => json.add_array_item_double(value),
                    None => json.add_array_item_null(),
                }
            }
            json.array_close();
        }
        json.array_close();
        schema(&mut json, sample);
    }
    Reply::json(status::OK, json.finalize())
}

/// Whether the command has the word `info`.
fn asks_for_info(command: &str) -> bool {
    let mut arguments = command.split_whitespace().skip(1);
    arguments.any(|word| word.trim_matches(['"', '\'']) == "info")
}

/// It has no module of its own in the options: it runs whenever the daemon offers it.
const MODULE: ModuleDef = ModuleDef {
    thread: "P[protocols]",
    ..proc_module(NAME, NAME, Start::Loop(|_| Ok(Box::new(|_| {}))))
};

/// Offers the Function among those of the host and samples for it at each tick. Call it after the collectors started,
/// and only when `proc.plugin` is on. False when the registry refused it.
pub fn register(setup: &Arc<Setup>, functions: &HostFunctions) -> bool {
    let latest = Arc::new(Mutex::new(Sample::default()));
    let shared = latest.clone();
    let update_every = setup.update_every;
    let mut reader = Reader::new(&setup.host_prefix);
    setup.env(&MODULE).spawn(MODULE.thread, move |worker| {
        let mut clock = Clock::new(update_every);
        let started = Instant::now();
        while let Some(tick) = worker.next(&mut clock) {
            let sample = worker.work(tick, |_| reader.sample(|| started.elapsed()));
            *shared.lock().unwrap_or_else(PoisonError::into_inner) = sample;
        }
    });

    let access = access_from_name("signed-in").0 | access_from_name("same-space").0;
    let definition = Definition {
        name: NAME.as_bytes(),
        help: HELP.as_bytes(),
        tags: b"top",
        timeout_s: 60,
        priority: 0,
        version: 3,
        access: nd_functions::Access(access),
    };
    let provider = local(move |call| {
        let sample = latest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        reply(&sample, asks_for_info(&call.command))
    });
    functions.register(Origin::Daemon, definition, provider)
}
