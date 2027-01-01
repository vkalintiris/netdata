// SPDX-License-Identifier: GPL-3.0-or-later
//! A machine that a test makes up. It gives the bytes that Windows would give.

use std::{
    io,
    sync::{Arc, Mutex, MutexGuard},
};

use nd_base::lock;
use nd_perfdata::CounterType;

use super::Source;

/// Ticks of all clocks in a second: they count units of 100 ns.
const SECOND: u64 = 10_000_000;
/// The names that every table in English has.
const ALWAYS: [&str; 3] = ["System", "Memory", "Process"];

/// One object of a [`Fake`]. Say the counters first, then the rows.
#[derive(Clone)]
pub struct FakeObject {
    name: String,
    counters: Vec<(String, CounterType)>,
    /// The name of the instance (None: the object has no instances), and a raw number for each counter.
    rows: Vec<(Option<String>, Vec<u64>)>,
}

impl FakeObject {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.into(),
            counters: Vec::new(),
            rows: Vec::new(),
        }
    }
    /// A counter of any type. A base (`AVERAGE_BASE`) comes right after its counter.
    #[must_use]
    pub fn counter(mut self, name: &str, kind: CounterType) -> Self {
        self.counters.push((name.into(), kind));
        self
    }
    /// Counters whose numbers are taken as they are (`PERF_COUNTER_LARGE_RAWCOUNT`).
    #[must_use]
    pub fn counters(self, names: &[&str]) -> Self {
        names.iter().fold(self, |object, name| {
            object.counter(name, CounterType::LARGE_RAWCOUNT)
        })
    }
    /// The values of an object without instances.
    #[must_use]
    pub fn row(mut self, values: &[u64]) -> Self {
        self.rows.push((None, values.into()));
        self
    }
    #[must_use]
    pub fn instance(mut self, name: &str, values: &[u64]) -> Self {
        self.rows.push((Some(name.into()), values.into()));
        self
    }
}

#[derive(Default)]
struct Machine {
    /// All that were ever there; the number of a name is twice its place, plus two.
    names: Vec<String>,
    objects: Vec<FakeObject>,
    seconds: u64,
    recorded: Option<Recorded>,
}

struct Recorded {
    block: Vec<u8>,
    names: Vec<u8>,
}

/// The counters of a made-up machine. A clone is the same machine: keep one to change what the module reads.
#[derive(Clone, Default)]
pub struct Fake(Arc<Mutex<Machine>>);

impl Fake {
    /// The objects that the machine has from now on. Its clocks go on by one second.
    pub fn set(&self, objects: impl IntoIterator<Item = FakeObject>) {
        let mut machine = self.machine();
        machine.objects = objects.into_iter().collect();
        machine.seconds += 1;
        let Machine { names, objects, .. } = &mut *machine;
        let counters = |object: &FakeObject| {
            let own = std::iter::once(object.name.clone());
            own.chain(object.counters.iter().map(|(name, _)| name.clone()))
                .collect::<Vec<_>>()
        };
        let new = ALWAYS.map(String::from).into_iter();
        for name in new.chain(objects.iter().flat_map(counters)) {
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }

    /// From now on a block that a real machine gave, with its table of names, in place of the objects.
    pub fn replay(&self, block: Vec<u8>, names: Vec<u8>) {
        self.machine().recorded = Some(Recorded { block, names });
    }

    fn machine(&self) -> MutexGuard<'_, Machine> {
        lock(&self.0)
    }
}

fn number(names: &[String], name: &str) -> u32 {
    let at = names.iter().position(|known| known == name).unwrap_or(0);
    at as u32 * 2 + 2
}

fn utf16(text: &str) -> impl Iterator<Item = u8> {
    text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes)
}

fn put(into: &mut Vec<u8>, values: &[u32]) {
    into.extend(values.iter().flat_map(|value| value.to_le_bytes()));
}

fn align(into: &mut Vec<u8>) {
    into.resize(into.len().next_multiple_of(8), 0);
}

fn set_length(into: &mut [u8], at: usize) {
    let length = (into.len() - at) as u32;
    if let Some(field) = into.get_mut(at..at + 4) {
        field.copy_from_slice(&length.to_le_bytes());
    }
}

impl FakeObject {
    /// As Windows lays it out; each value has 8 bytes of room.
    fn write(&self, into: &mut Vec<u8>, names: &[String], clock: u64) {
        let start = into.len();
        let count = self.counters.len() as u32;
        let has_instances =
            self.rows.iter().any(|(name, _)| name.is_some()) || self.rows.is_empty();
        let instances = if has_instances {
            self.rows.len() as u32
        } else {
            u32::MAX
        };
        let name = number(names, &self.name);
        put(into, &[0, 64 + 40 * count, 64, name, 0, 0, 0, 0]);
        put(into, &[count, 0, instances, 0]);
        into.extend(clock.to_le_bytes());
        into.extend(SECOND.to_le_bytes());
        for (at, (name, kind)) in self.counters.iter().enumerate() {
            let size = if kind.0 & 0x300 == 0x100 { 8 } else { 4 };
            let offset = 8 + 8 * at as u32;
            put(into, &[40, number(names, name), 0, 0, 0, 0, 0]);
            put(into, &[kind.0, size, offset]);
        }
        for (name, values) in &self.rows {
            if let Some(name) = name {
                let instance = into.len();
                let text: Vec<u8> = utf16(name).collect();
                put(into, &[0, 0, 0, u32::MAX, 24, text.len() as u32]);
                into.extend(text);
                align(into);
                set_length(into, instance);
            }
            put(into, &[8 + 8 * count, 0]);
            for at in 0..self.counters.len() {
                into.extend(values.get(at).copied().unwrap_or(0).to_le_bytes());
            }
        }
        set_length(into, start);
    }
}

impl Source for Fake {
    fn data(&self, objects: &[u32], into: &mut Vec<u8>) -> io::Result<()> {
        let machine = self.machine();
        if let Some(recorded) = &machine.recorded {
            into.clone_from(&recorded.block);
            return Ok(());
        }
        let clock = machine.seconds * SECOND;
        let asked: Vec<_> = machine
            .objects
            .iter()
            .filter(|object| objects.contains(&number(&machine.names, &object.name)))
            .collect();
        into.clear();
        into.extend(utf16("PERF").take(8));
        put(into, &[1, 1, 1, 0, 88, asked.len() as u32, 0]);
        into.resize(56, 0);
        for time in [clock, SECOND, clock] {
            into.extend(time.to_le_bytes());
        }
        into.resize(88, 0);
        for object in asked {
            object.write(into, &machine.names, clock);
        }
        let total = into.len() as u32;
        if let Some(field) = into.get_mut(20..24) {
            field.copy_from_slice(&total.to_le_bytes());
        }
        Ok(())
    }

    fn names(&self) -> io::Result<Vec<u8>> {
        let machine = self.machine();
        if let Some(recorded) = &machine.recorded {
            return Ok(recorded.names.clone());
        }
        let mut bytes = Vec::new();
        for (at, name) in machine.names.iter().enumerate() {
            bytes.extend(utf16(&(at * 2 + 2).to_string()));
            bytes.extend(utf16(name));
        }
        bytes.extend([0, 0]);
        Ok(bytes)
    }
}
