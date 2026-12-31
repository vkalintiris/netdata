// SPDX-License-Identifier: GPL-3.0-or-later
//! The HotSpot PerfData format, version 2: from a copy of the file to the few counters we chart.
//!
//! The input is written by the watched process, so every offset and length in it is checked, and
//! nothing but numbers leaves this module: no names, no properties.

/// The largest file that is read.
pub const MAX_BYTES: usize = 64 * 1024;
/// The fixed prologue. It is read a second time to see that the file did not change meanwhile.
pub const HEADER_BYTES: usize = 32;

const ENTRY_HEADER: usize = 20;
const MAX_ENTRIES: usize = 1024;
/// The magic number has a fixed byte order; what follows is in the order of the writer.
const MAGIC: [u8; 4] = [0xca, 0xfe, 0xc0, 0xc0];

/// One value of a JVM. Only `Present` carries a measurement; the others are never charted as zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Signal {
    #[default]
    Missing,
    /// Never above `i64::MAX`, so it always fits a dimension.
    Present(u64),
    Invalid,
    /// A value we know nothing about, such as of a new collector.
    Unsupported,
}

impl Signal {
    pub fn value(self) -> Option<u64> {
        match self {
            Signal::Present(value) => Some(value),
            _ => None,
        }
    }

    fn sum(self, other: Signal) -> Signal {
        match (self, other) {
            (Signal::Present(a), Signal::Present(b)) => match a.checked_add(b) {
                Some(total) if total <= i64::MAX as u64 => Signal::Present(total),
                _ => Signal::Invalid,
            },
            (Signal::Present(_), failed) | (failed, _) => failed,
        }
    }
}

/// The garbage collectors whose heap layout and counters are understood.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Policy {
    #[default]
    Unknown,
    Serial,
    Parallel,
    G1,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reading {
    /// Java version of the specification, 0 when it is not one that was tried.
    pub java_major: u32,
    pub policy: Policy,
    pub live_threads: Signal,
    pub loaded_classes: Signal,
    pub heap_used_bytes: Signal,
    pub young_collections: Signal,
    pub full_collections: Signal,
    pub g1_concurrent_phases: Signal,
    /// The JVM's own clock: it stands still while the JVM is stopped. Not every version has it.
    pub ticks: Signal,
}

/// The versions whose names of counters were verified against the JVM's own beans.
pub const TRIED_VERSIONS: [u32; 5] = [8, 11, 17, 21, 25];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    Malformed,
    Unsupported,
    Incomplete,
    Changed,
    Limit,
    Duplicate,
}

const UNITS_NONE: u8 = 1;
const UNITS_BYTES: u8 = 2;
const UNITS_TICKS: u8 = 3;
const UNITS_EVENTS: u8 = 4;
const UNITS_STRING: u8 = 5;
const CONSTANT: u8 = 1;
const MONOTONIC: u8 = 2;
const VARIABLE: u8 = 3;

/// One record, already checked to lie within the file.
#[derive(Clone, Copy)]
struct Entry<'a> {
    units: u8,
    variability: u8,
    value: Value<'a>,
}

#[derive(Clone, Copy)]
enum Value<'a> {
    Long(u64),
    Bytes(&'a [u8]),
}

const KEYS: [&[u8]; 22] = [
    b"java.property.java.vm.specification.version",
    b"sun.gc.policy.name",
    b"java.threads.live",
    b"java.cls.loadedClasses",
    b"java.cls.sharedLoadedClasses",
    b"sun.os.hrt.ticks",
    b"sun.gc.generation.0.spaces",
    b"sun.gc.generation.1.spaces",
    b"sun.gc.generation.0.space.0.name",
    b"sun.gc.generation.0.space.1.name",
    b"sun.gc.generation.0.space.2.name",
    b"sun.gc.generation.1.space.0.name",
    b"sun.gc.generation.0.space.0.used",
    b"sun.gc.generation.0.space.1.used",
    b"sun.gc.generation.0.space.2.used",
    b"sun.gc.generation.1.space.0.used",
    b"sun.gc.collector.0.name",
    b"sun.gc.collector.1.name",
    b"sun.gc.collector.2.name",
    b"sun.gc.collector.0.invocations",
    b"sun.gc.collector.1.invocations",
    b"sun.gc.collector.2.invocations",
];
const VERSION: usize = 0;
const POLICY: usize = 1;
const THREADS: usize = 2;
const LOADED: usize = 3;
const SHARED: usize = 4;
const TICKS: usize = 5;
const YOUNG_SPACES: usize = 6;
const OLD_SPACES: usize = 7;
const SPACE_NAMES: usize = 8;
const SPACE_USED: usize = 12;
const GC_NAMES: usize = 16;
const GC_COUNTS: usize = 19;

struct Index<'a> {
    entries: [Option<Entry<'a>>; KEYS.len()],
    /// A space beyond the four that the heap estimate adds up.
    extra_space: bool,
}

impl<'a> Index<'a> {
    fn get(&self, key: usize) -> Option<Entry<'a>> {
        self.entries.get(key).copied().flatten()
    }

    fn number(&self, key: usize, units: u8, variability: u8) -> Signal {
        match self.get(key) {
            None => Signal::Missing,
            Some(Entry {
                units: u,
                variability: v,
                value: Value::Long(value),
            }) if u == units && v == variability && value <= i64::MAX as u64 => {
                Signal::Present(value)
            }
            Some(_) => Signal::Invalid,
        }
    }

    /// A constant text; the error says why there is none.
    fn text(&self, key: usize) -> Result<&'a [u8], Signal> {
        let entry = self.get(key).ok_or(Signal::Missing)?;
        match (entry.units, entry.variability, entry.value) {
            (UNITS_STRING, CONSTANT, Value::Bytes(bytes)) => match bytes.split_last() {
                Some((0, text)) if !text.contains(&0) => Ok(text),
                _ => Err(Signal::Invalid),
            },
            _ => Err(Signal::Invalid),
        }
    }

    fn expect_text(&self, key: usize, expected: &str) -> Result<(), Signal> {
        if self.text(key)? == expected.as_bytes() {
            Ok(())
        } else {
            Err(Signal::Unsupported)
        }
    }
}

fn u32_at(bytes: &[u8], at: usize) -> Option<usize> {
    let word = bytes.get(at..at.checked_add(4)?)?;
    usize::try_from(u32::from_le_bytes(word.try_into().ok()?)).ok()
}

/// One record at the start of `rest`: its name, its value, and its size.
fn entry(rest: &[u8]) -> Result<(&[u8], Entry<'_>, usize), DecodeError> {
    use DecodeError::{Malformed, Unsupported};

    let field = |at| u32_at(rest, at).ok_or(Malformed);
    let (size, name_at, vector, data_at) = (field(0)?, field(4)?, field(8)?, field(16)?);
    if size > rest.len() || size % 8 != 0 || name_at != ENTRY_HEADER || data_at <= name_at {
        return Err(Malformed);
    }
    let record = rest.get(..size).ok_or(Malformed)?;
    let name = record.get(name_at..data_at).ok_or(Malformed)?;
    let end = name.iter().position(|&b| b == 0).ok_or(Malformed)?;
    let name = name.get(..end).filter(|n| !n.is_empty()).ok_or(Malformed)?;
    let data = record
        .get(data_at..)
        .filter(|d| !d.is_empty())
        .ok_or(Malformed)?;
    let value = match record.get(12) {
        Some(b'J') => {
            if vector != 0 || data_at % 8 != 0 {
                return Err(Malformed);
            }
            Value::Long(u64::from_le_bytes(data.try_into().map_err(|_| Malformed)?))
        }
        Some(b'B') => {
            let bytes = data.get(..vector).ok_or(Malformed)?;
            if !bytes.contains(&0) {
                return Err(Malformed);
            }
            Value::Bytes(bytes)
        }
        _ => return Err(Unsupported),
    };
    let entry = Entry {
        units: *record.get(14).ok_or(Malformed)?,
        variability: *record.get(15).ok_or(Malformed)?,
        value,
    };
    Ok((name, entry, size))
}

fn index(image: &[u8]) -> Result<Index<'_>, DecodeError> {
    use DecodeError::{Duplicate, Incomplete, Limit, Malformed, Unsupported};

    let header = image.get(..HEADER_BYTES).ok_or(Malformed)?;
    if !header.starts_with(&MAGIC) {
        return Err(Malformed);
    }
    // little endian, version 2.0
    if header.get(4..7) != Some(&[1, 2, 0]) {
        return Err(Unsupported);
    }
    // the writer has finished its setup, and nothing overflowed
    if header.get(7) != Some(&1) || u32_at(header, 12) != Some(0) {
        return Err(Incomplete);
    }
    let field = |at| u32_at(header, at).ok_or(Malformed);
    let (used, start, count) = (field(8)?, field(24)?, field(28)?);
    if count > MAX_ENTRIES {
        return Err(Limit);
    }
    let mut rest = image
        .get(..used)
        .and_then(|u| u.get(start..))
        .ok_or(Malformed)?;
    if start != HEADER_BYTES || count == 0 || count > rest.len() / ENTRY_HEADER {
        return Err(Malformed);
    }

    let mut index = Index {
        entries: [None; KEYS.len()],
        extra_space: false,
    };
    for _ in 0..count {
        let (name, entry, size) = entry(rest)?;
        match KEYS.iter().position(|key| *key == name) {
            Some(key) => {
                let slot = index.entries.get_mut(key).ok_or(Malformed)?;
                if slot.replace(entry).is_some() {
                    return Err(Duplicate);
                }
            }
            None => {
                let generation = name.starts_with(b"sun.gc.generation.");
                let space = name.windows(7).any(|w| w == b".space.");
                index.extra_space |= generation && space && name.ends_with(b".used");
            }
        }
        rest = rest.get(size..).ok_or(Malformed)?;
    }
    if !rest.is_empty() {
        return Err(Malformed);
    }
    Ok(index)
}

/// The sum of eden, both survivor spaces and the old space.
fn heap_used(index: &Index<'_>, policy: Policy) -> Signal {
    let young = index.number(YOUNG_SPACES, UNITS_NONE, CONSTANT);
    let old = index.number(OLD_SPACES, UNITS_NONE, CONSTANT);
    let (Signal::Present(young), Signal::Present(old)) = (young, old) else {
        return young.sum(old);
    };
    if index.extra_space || young != 3 || old != 1 {
        return Signal::Unsupported;
    }
    let last = if policy == Policy::G1 { "space" } else { "old" };
    let mut total = Signal::Present(0);
    for (space, name) in ["eden", "s0", "s1", last].into_iter().enumerate() {
        if let Err(why) = index.expect_text(SPACE_NAMES + space, name) {
            return why;
        }
        total = total.sum(index.number(SPACE_USED + space, UNITS_BYTES, VARIABLE));
    }
    total
}

/// The names of the young, full and concurrent collectors, which changed after Java 11.
fn collector_names(major: u32, policy: Policy) -> [Option<&'static str>; 3] {
    let legacy = major <= 11;
    let [young, full, concurrent] = match (policy, legacy) {
        (Policy::Serial, true) => [Some("Copy"), Some("MSC"), None],
        (Policy::Parallel, true) => [Some("PSScavenge"), Some("PSParallelCompact"), None],
        (Policy::G1, true) => [
            Some("G1 incremental collections"),
            Some("G1 stop-the-world full collections"),
            Some("G1 stop-the-world phases"),
        ],
        (Policy::Serial, false) => [
            Some("Serial young collection pauses"),
            Some("Serial full collection pauses"),
            None,
        ],
        (Policy::Parallel, false) => [
            Some("Parallel young collection pauses"),
            Some("Parallel full collection pauses"),
            None,
        ],
        (Policy::G1, false) => [
            Some("G1 young collection pauses"),
            Some("G1 full collection pauses"),
            Some("G1 concurrent cycle pauses"),
        ],
        (Policy::Unknown, _) => [None, None, None],
    };
    // Java 8 has no third G1 counter
    [young, full, concurrent.filter(|_| major != 8)]
}

fn collections(index: &Index<'_>, slot: usize, name: Option<&str>) -> Signal {
    let Some(name) = name else {
        return Signal::Unsupported;
    };
    match index.expect_text(GC_NAMES + slot, name) {
        Ok(()) => index.number(GC_COUNTS + slot, UNITS_EVENTS, MONOTONIC),
        Err(why) => why,
    }
}

/// Decodes one private copy of a file. `header_again` is the prologue, read once more from the
/// same file after the copy was made.
pub fn decode(image: &[u8], header_again: &[u8]) -> Result<Reading, DecodeError> {
    if image.len() > MAX_BYTES {
        return Err(DecodeError::Limit);
    }
    let header = image.get(..HEADER_BYTES).ok_or(DecodeError::Malformed)?;
    if header != header_again {
        return Err(DecodeError::Changed);
    }
    let index = index(image)?;

    let live_threads = match index.number(THREADS, UNITS_NONE, VARIABLE) {
        Signal::Present(n) if n == 0 || n > i32::MAX as u64 => Signal::Invalid,
        threads => threads,
    };
    let loaded_classes = index
        .number(LOADED, UNITS_EVENTS, MONOTONIC)
        .sum(index.number(SHARED, UNITS_EVENTS, MONOTONIC));
    let mut reading = Reading {
        live_threads,
        loaded_classes,
        ticks: index.number(TICKS, UNITS_TICKS, MONOTONIC),
        ..Reading::default()
    };

    let version = index.text(VERSION);
    let policy = index.text(POLICY);
    reading.java_major = match version {
        Ok(b"1.8") => 8,
        Ok(b"11") => 11,
        Ok(b"17") => 17,
        Ok(b"21") => 21,
        Ok(b"25") => 25,
        _ => 0,
    };
    reading.policy = match policy {
        Ok(b"Copy:MSC") => Policy::Serial,
        Ok(b"ParScav:MSC") => Policy::Parallel,
        Ok(b"GarbageFirst") => Policy::G1,
        _ => Policy::Unknown,
    };

    if reading.java_major != 0 && reading.policy != Policy::Unknown {
        let [young, full, concurrent] = collector_names(reading.java_major, reading.policy);
        reading.heap_used_bytes = heap_used(&index, reading.policy);
        reading.young_collections = collections(&index, 0, young);
        reading.full_collections = collections(&index, 1, full);
        reading.g1_concurrent_phases = collections(&index, 2, concurrent);
    } else {
        // the layout of the heap depends on both, so say why it is unknown
        let why = match (version, policy) {
            (Err(Signal::Invalid), _) | (_, Err(Signal::Invalid)) => Signal::Invalid,
            (Err(_), _) | (_, Err(_)) => Signal::Missing,
            _ => Signal::Unsupported,
        };
        reading.heap_used_bytes = why;
        reading.young_collections = why;
        reading.full_collections = why;
        reading.g1_concurrent_phases = why;
    }
    Ok(reading)
}

#[cfg(test)]
mod tests;
