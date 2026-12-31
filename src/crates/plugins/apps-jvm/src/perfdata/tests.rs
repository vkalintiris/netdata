// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

/// Builds a file as a JVM lays it out.
struct File(Vec<u8>);

impl File {
    fn new() -> File {
        let mut header = vec![0; HEADER_BYTES];
        header[..8].copy_from_slice(&[0xca, 0xfe, 0xc0, 0xc0, 1, 2, 0, 1]);
        header[24] = HEADER_BYTES as u8;
        File(header)
    }

    fn put(&mut self, at: usize, value: u32) {
        self.0[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn entry(&mut self, name: &str, kind: u8, units: u8, variability: u8, data: &[u8]) {
        let data_at = (ENTRY_HEADER + name.len() + 1).next_multiple_of(8);
        let size = (data_at + data.len()).next_multiple_of(8);
        let start = self.0.len();
        self.0.resize(start + size, 0);
        self.put(start, size as u32);
        self.put(start + 4, ENTRY_HEADER as u32);
        self.put(start + 8, if kind == b'B' { data.len() as u32 } else { 0 });
        self.0[start + 12] = kind;
        self.0[start + 14] = units;
        self.0[start + 15] = variability;
        self.put(start + 16, data_at as u32);
        self.0[start + ENTRY_HEADER..start + ENTRY_HEADER + name.len()]
            .copy_from_slice(name.as_bytes());
        self.0[start + data_at..start + data_at + data.len()].copy_from_slice(data);
        let used = self.0.len() as u32;
        let count = u32::from_le_bytes(self.0[28..32].try_into().unwrap()) + 1;
        self.put(8, used);
        self.put(28, count);
    }

    fn number(&mut self, name: &str, value: u64, units: u8, variability: u8) {
        self.entry(name, b'J', units, variability, &value.to_le_bytes());
    }

    fn text(&mut self, name: &str, value: &str) {
        let mut bytes = value.as_bytes().to_vec();
        bytes.push(0);
        self.entry(name, b'B', UNITS_STRING, CONSTANT, &bytes);
    }

    fn decode(&self) -> Result<Reading, DecodeError> {
        decode(&self.0, &self.0[..HEADER_BYTES])
    }
}

/// A complete JVM: 9 threads, 461 classes, four spaces of 100, 200, 300 and `old` bytes.
fn jvm(version: &str, policy: &str, old: u64, ticks: u64) -> File {
    let mut f = File::new();
    f.text("java.property.java.vm.specification.version", version);
    f.text("sun.gc.policy.name", policy);
    f.number("java.threads.live", 9, UNITS_NONE, VARIABLE);
    f.number("java.cls.loadedClasses", 400, UNITS_EVENTS, MONOTONIC);
    f.number("java.cls.sharedLoadedClasses", 61, UNITS_EVENTS, MONOTONIC);
    f.number("sun.os.hrt.ticks", ticks, UNITS_TICKS, MONOTONIC);
    f.number("sun.gc.generation.0.spaces", 3, UNITS_NONE, CONSTANT);
    f.number("sun.gc.generation.1.spaces", 1, UNITS_NONE, CONSTANT);
    let last = if policy == "GarbageFirst" {
        "space"
    } else {
        "old"
    };
    for (i, name) in ["eden", "s0", "s1", last].into_iter().enumerate() {
        let (generation, space) = if i < 3 { (0, i) } else { (1, 0) };
        let prefix = format!("sun.gc.generation.{generation}.space.{space}");
        f.text(&format!("{prefix}.name"), name);
        let used = if i < 3 { 100 * (i as u64 + 1) } else { old };
        f.number(&format!("{prefix}.used"), used, UNITS_BYTES, VARIABLE);
    }
    let major: u32 = if version == "1.8" {
        8
    } else {
        version.parse().unwrap_or(0)
    };
    let policy = match policy {
        "Copy:MSC" => Policy::Serial,
        "ParScav:MSC" => Policy::Parallel,
        "GarbageFirst" => Policy::G1,
        _ => Policy::Unknown,
    };
    for (slot, name) in collector_names(major, policy).into_iter().enumerate() {
        if let Some(name) = name {
            f.text(&format!("sun.gc.collector.{slot}.name"), name);
            f.number(
                &format!("sun.gc.collector.{slot}.invocations"),
                slot as u64 + 2,
                UNITS_EVENTS,
                MONOTONIC,
            );
        }
    }
    f
}

#[test]
fn every_tried_version_and_collector() {
    for version in ["1.8", "11", "17", "21", "25"] {
        for policy in ["Copy:MSC", "ParScav:MSC", "GarbageFirst"] {
            let reading = jvm(version, policy, 1000, 5).decode().unwrap();
            let g1 = policy == "GarbageFirst" && version != "1.8";
            assert_eq!(
                reading.heap_used_bytes,
                Signal::Present(1600),
                "{version} {policy}"
            );
            assert_eq!(reading.live_threads, Signal::Present(9));
            assert_eq!(reading.loaded_classes, Signal::Present(461));
            assert_eq!(reading.young_collections, Signal::Present(2));
            assert_eq!(reading.full_collections, Signal::Present(3));
            let phases = if g1 {
                Signal::Present(4)
            } else {
                Signal::Unsupported
            };
            assert_eq!(reading.g1_concurrent_phases, phases, "{version} {policy}");
        }
    }
}

#[test]
fn unknown_version_or_collector_keeps_the_independent_values() {
    for (version, policy) in [("26", "GarbageFirst"), ("21", "Z")] {
        let reading = jvm(version, policy, 1, 1).decode().unwrap();
        assert_eq!(reading.heap_used_bytes, Signal::Unsupported);
        assert_eq!(reading.young_collections, Signal::Unsupported);
        assert_eq!(reading.live_threads, Signal::Present(9));
    }
    let mut f = File::new();
    f.number("java.cls.loadedClasses", 5, UNITS_EVENTS, MONOTONIC);
    let reading = f.decode().unwrap();
    assert_eq!(reading.heap_used_bytes, Signal::Missing);
    assert_eq!(reading.loaded_classes, Signal::Missing);
    assert_eq!(reading.ticks, Signal::Missing);
}

#[test]
fn wrong_values_are_not_zeros() {
    let mut f = jvm("21", "GarbageFirst", 1, 1);
    f.number("sun.gc.generation.0.space.3.used", 1, UNITS_BYTES, VARIABLE);
    assert_eq!(f.decode().unwrap().heap_used_bytes, Signal::Unsupported);

    let reading = jvm("21", "GarbageFirst", i64::MAX as u64, 1)
        .decode()
        .unwrap();
    assert_eq!(reading.heap_used_bytes, Signal::Invalid);

    let mut f = File::new();
    f.number("java.threads.live", 0, UNITS_NONE, VARIABLE);
    f.number("sun.os.hrt.ticks", u64::MAX, UNITS_TICKS, MONOTONIC);
    f.number("sun.gc.policy.name", 1, UNITS_NONE, CONSTANT);
    let reading = f.decode().unwrap();
    assert_eq!(reading.live_threads, Signal::Invalid);
    assert_eq!(reading.ticks, Signal::Invalid);
    assert_eq!(reading.full_collections, Signal::Invalid);
}

#[test]
fn damaged_envelopes() {
    use DecodeError::*;
    let mut good = File::new();
    good.number("java.threads.live", 7, UNITS_NONE, VARIABLE);
    assert!(good.decode().is_ok());

    for size in 0..good.0.len() {
        let cut = &good.0[..size];
        let header = cut.get(..HEADER_BYTES).unwrap_or(cut);
        assert_eq!(decode(cut, header), Err(Malformed), "{size}");
    }
    let mut changed = good.0[..HEADER_BYTES].to_vec();
    changed[20] ^= 1;
    assert_eq!(decode(&good.0, &changed), Err(Changed));
    assert_eq!(decode(&vec![0; MAX_BYTES + 1], &[]), Err(Limit));

    let cases: &[(usize, u32, DecodeError)] = &[
        (0, 0, Malformed),
        (4, 0, Unsupported),
        (4, 0x0100_0301, Unsupported),
        (4, 0x0000_0201, Incomplete),
        (8, u32::MAX, Malformed),
        (12, 1, Incomplete),
        (24, 0, Malformed),
        (28, 1025, Limit),
        (28, 0, Malformed),
        (28, 2, Malformed),
        (32, 0, Malformed),
        (32, u32::MAX, Malformed),
        (36, 16, Malformed),
        (40, 1, Malformed),
        (44, u32::from(b'D'), Unsupported),
        (48, 20, Malformed),
        (48, u32::MAX, Malformed),
        (48, 39, Malformed),
    ];
    for &(at, value, error) in cases {
        let mut f = File(good.0.clone());
        f.put(at, value);
        assert_eq!(f.decode(), Err(error), "offset {at}, value {value}");
    }

    let mut twice = File(good.0.clone());
    twice.number("java.threads.live", 7, UNITS_NONE, VARIABLE);
    assert_eq!(twice.decode(), Err(Duplicate));
}

#[test]
fn any_flipped_byte_is_survived() {
    let good = jvm("17", "GarbageFirst", 1, 1);
    for at in 0..good.0.len() {
        for flip in [0x01, 0x80, 0xff] {
            let mut f = File(good.0.clone());
            f.0[at] ^= flip;
            if let Ok(reading) = f.decode() {
                assert!(reading.live_threads.value().unwrap_or(0) <= i32::MAX as u64);
                assert!(reading.heap_used_bytes.value().unwrap_or(0) <= i64::MAX as u64);
            }
        }
    }
}
