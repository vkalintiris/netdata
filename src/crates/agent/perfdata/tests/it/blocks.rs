// SPDX-License-Identifier: GPL-3.0-or-later

//! Builds data blocks and name tables as Windows lays them out.

use nd_perfdata::{Block, CounterType, Names, Sample};

pub const TICKS: i64 = 1_000;
pub const TICKS_PER_SECOND: i64 = 100;
pub const TIME_100NS: i64 = 50_000_000;
pub const OBJECT_TIME: i64 = 7_000;
pub const OBJECT_FREQUENCY: i64 = 1_000;

#[derive(Default)]
struct Bytes(Vec<u8>);

impl Bytes {
    fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend(v.to_le_bytes());
        self
    }

    fn i64(&mut self, v: i64) -> &mut Self {
        self.0.extend(v.to_le_bytes());
        self
    }

    fn align(&mut self) {
        self.0.resize(self.0.len().next_multiple_of(8), 0);
    }

    fn put(&mut self, offset: usize, v: u32) {
        self.0[offset..offset + 4].copy_from_slice(&v.to_le_bytes());
    }
}

pub fn utf16(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

pub struct Instance {
    pub name: Vec<u8>,
    pub parent: (u32, u32),
    pub unique_id: i32,
    /// The counter block without its length.
    pub values: Vec<u8>,
}

pub fn instance(name: &str, values: Vec<u8>) -> Instance {
    Instance {
        name: utf16(name),
        parent: (0, 0),
        unique_id: -1,
        values,
    }
}

pub struct Object {
    name_number: u32,
    code_page: u32,
    /// Name number, type, offset in the counter block, size.
    counters: Vec<(u32, CounterType, u32, u32)>,
    instances: Option<Vec<Instance>>,
    single: Vec<u8>,
}

impl Object {
    pub fn single(name_number: u32, values: Vec<u8>) -> Self {
        Self {
            name_number,
            code_page: 0,
            counters: Vec::new(),
            instances: None,
            single: values,
        }
    }

    pub fn instanced(name_number: u32, instances: Vec<Instance>) -> Self {
        Self {
            instances: Some(instances),
            ..Self::single(name_number, Vec::new())
        }
    }

    pub fn code_page(mut self, code_page: u32) -> Self {
        self.code_page = code_page;
        self
    }

    /// `offset` counts from the start of the counter block, so the first value is at 8.
    pub fn counter(self, name_number: u32, kind: CounterType, offset: u32) -> Self {
        let size = if kind.0 & 0x100 == 0 { 4 } else { 8 };
        self.sized_counter(name_number, kind, offset, size)
    }

    /// A counter whose size field may contradict its type.
    pub fn sized_counter(
        mut self,
        name_number: u32,
        kind: CounterType,
        offset: u32,
        size: u32,
    ) -> Self {
        self.counters.push((name_number, kind, offset, size));
        self
    }

    fn build(&self) -> Vec<u8> {
        let mut b = Bytes::default();
        let definitions = 64 + 40 * self.counters.len() as u32;
        let count = self.instances.as_ref().map_or(-1, |i| i.len() as i32);
        b.u32(0).u32(definitions).u32(64).u32(self.name_number);
        b.u32(0).u32(0).u32(0).u32(0);
        b.u32(self.counters.len() as u32).u32(0);
        b.u32(count as u32).u32(self.code_page);
        b.i64(OBJECT_TIME).i64(OBJECT_FREQUENCY);
        for &(name, kind, offset, size) in &self.counters {
            b.u32(40).u32(name).u32(0).u32(0).u32(0).u32(0).u32(0);
            b.u32(kind.0).u32(size).u32(offset);
        }

        let block = |b: &mut Bytes, values: &[u8]| {
            // The values begin at offset 8, after the length and padding.
            let length = (8 + values.len()).next_multiple_of(8) as u32;
            let start = b.0.len();
            b.u32(length).u32(0);
            b.0.extend(values);
            b.0.resize(start + length as usize, 0);
        };
        match &self.instances {
            None => block(&mut b, &self.single),
            Some(instances) => {
                for i in instances {
                    let start = b.0.len();
                    b.u32(0).u32(i.parent.0).u32(i.parent.1);
                    b.u32(i.unique_id as u32).u32(24).u32(i.name.len() as u32);
                    b.0.extend(&i.name);
                    b.align();
                    let length = (b.0.len() - start) as u32;
                    b.put(start, length);
                    block(&mut b, &i.values);
                }
            }
        }
        b.align();
        let total = b.0.len() as u32;
        b.put(0, total);
        b.0
    }
}

pub fn block(objects: &[Object]) -> Vec<u8> {
    let system = utf16("HOST");
    let mut b = Bytes(utf16("PERF"));
    b.0.truncate(8);
    let header = (88 + system.len()).next_multiple_of(8) as u32;
    b.u32(1).u32(1).u32(1).u32(0).u32(header);
    b.u32(objects.len() as u32).u32(0);
    b.0.resize(56, 0);
    b.i64(TICKS).i64(TICKS_PER_SECOND).i64(TIME_100NS);
    b.u32(system.len() as u32).u32(88);
    b.0.extend(system);
    b.align();
    for object in objects {
        b.0.extend(object.build());
    }
    let total = b.0.len() as u32;
    b.put(20, total);
    b.0
}

pub fn multi_sz(pairs: &[(&str, &str)]) -> Vec<u8> {
    let mut bytes: Vec<u8> = pairs
        .iter()
        .flat_map(|&(number, name)| [utf16(number), utf16(name)].concat())
        .collect();
    bytes.extend([0, 0]);
    bytes
}

pub fn names() -> Names {
    Names::parse(&multi_sz(&[
        ("2", "System"),
        ("4", "Memory"),
        ("230", "Process"),
        ("10", "Disk"),
        ("12", "Reads/sec"),
        ("14", "Latency"),
        ("16", "Latency Base"),
        ("18", "Bytes"),
        ("20", "Thread"),
    ]))
}

pub fn words(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// What the reader makes of the counter "Bytes" of "Memory", an object without instances.
pub fn memory_bytes(block: &[u8]) -> Option<Sample> {
    let names = names();
    let block = Block::parse(block).unwrap();
    let object = block.object(&names, "Memory").unwrap().unwrap();
    let counter = object.counter(&names, "Bytes").unwrap();
    object.row().unwrap().unwrap().sample(&counter)
}
