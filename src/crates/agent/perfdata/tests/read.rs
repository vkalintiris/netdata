// SPDX-License-Identifier: GPL-3.0-or-later

mod support;

use nd_perfdata::{Block, CounterType, Error, Names, Parent};
use support::*;

/// Disks with a rate, an average with its base and a 64-bit size, then an object without instances.
fn disks() -> Vec<u8> {
    let row = |reads: u32, latency: u32, base: u32, bytes: u64| {
        let mut values = words(&[reads, latency, base, 0]);
        values.extend(bytes.to_le_bytes());
        values
    };
    block(&[
        Object::instanced(
            10,
            vec![
                instance("0 C:", row(5, 6, 7, 1 << 40)),
                instance("_Total", row(50, 60, 70, 2)),
            ],
        )
        .counter(12, CounterType::COUNTER, 8)
        .counter(14, CounterType::AVERAGE_TIMER, 12)
        .counter(16, CounterType::AVERAGE_BASE, 16)
        .counter(18, CounterType::LARGE_RAWCOUNT, 24),
        Object::single(4, words(&[123])).counter(18, CounterType::RAWCOUNT, 8),
    ])
}

#[test]
fn objects_instances_and_counters() {
    let bytes = disks();
    let names = names();
    let block = Block::parse(&bytes).unwrap();
    assert_eq!(block.clocks().ticks, TICKS);
    assert_eq!(block.objects().count(), 2);

    let disk = block.object(&names, "Disk").unwrap().unwrap();
    assert!(disk.has_instances());
    assert!(disk.row().unwrap().is_none());
    assert_eq!(disk.counters().count(), 4);
    assert!(disk.counter(&names, "Latency Base").is_none());
    let [bytes_used, reads, latency, absent] =
        disk.columns(&names, ["Bytes", "Reads/sec", "Latency", "No such"]);
    assert!(absent.is_none());

    let rows: Vec<_> = disk.instances().map(Result::unwrap).collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].name, "0 C:");
    assert_eq!(rows[1].name.to_string(), "_Total");
    assert_eq!((rows[0].parent, rows[0].unique_id), (None, None));

    let reads = rows[0].row.sample(&reads.unwrap()).unwrap();
    assert_eq!((reads.value, reads.base), (5, None));
    assert_eq!((reads.time, reads.frequency), (TICKS, TICKS_PER_SECOND));
    let latency = rows[1].row.sample(&latency.unwrap()).unwrap();
    assert_eq!((latency.value, latency.base), (60, Some(70)));
    let size = rows[0].row.sample(&bytes_used.unwrap()).unwrap();
    assert_eq!(size.value, 1 << 40);

    let memory = block.object(&names, "Memory").unwrap().unwrap();
    assert!(!memory.has_instances());
    assert_eq!(memory.instances().count(), 0);
    let counter = memory.counter(&names, "Bytes").unwrap();
    let row = memory.row().unwrap().unwrap();
    assert_eq!(row.sample(&counter).unwrap().value, 123);

    assert!(block.object(&names, "System").unwrap().is_none());
}

#[test]
fn clocks_go_with_the_type() {
    let names = names();
    let kinds = [
        (CounterType::COUNTER, TICKS, TICKS_PER_SECOND),
        (CounterType::TIMER_100NS, TIME_100NS, 10_000_000),
        (CounterType::OBJ_TIME_TIMER, OBJECT_TIME, OBJECT_FREQUENCY),
        (CounterType::ELAPSED_TIME, OBJECT_TIME, OBJECT_FREQUENCY),
        (CounterType::QUEUELEN_100NS, TIME_100NS, 10_000_000),
    ];
    for (kind, time, frequency) in kinds {
        let bytes = block(&[Object::single(4, words(&[1, 0])).counter(18, kind, 8)]);
        let block = Block::parse(&bytes).unwrap();
        let object = block.object(&names, "Memory").unwrap().unwrap();
        let counter = object.counter(&names, "Bytes").unwrap();
        let sample = object.row().unwrap().unwrap().sample(&counter).unwrap();
        assert_eq!(
            (sample.time, sample.frequency),
            (time, frequency),
            "{kind:?}"
        );
    }
}

#[test]
fn base_missing_or_not_a_base() {
    let names = names();
    let fraction = |second: Option<CounterType>| {
        let mut object =
            Object::single(4, words(&[1, 4])).counter(18, CounterType::RAW_FRACTION, 8);
        if let Some(kind) = second {
            object = object.counter(16, kind, 12);
        }
        let bytes = block(&[object]);
        let block = Block::parse(&bytes).unwrap();
        let object = block.object(&names, "Memory").unwrap().unwrap();
        let counter = object.counter(&names, "Bytes").unwrap();
        object.row().unwrap().unwrap().sample(&counter).unwrap()
    };
    assert_eq!(
        fraction(Some(CounterType::RAW_BASE)).value(None),
        Some(25.0)
    );
    assert_eq!(fraction(None).value(None), None);
    assert_eq!(fraction(Some(CounterType::RAWCOUNT)).value(None), None);
}

#[test]
fn values_outside_of_the_row_and_types_without_value() {
    let names = names();
    for (kind, offset) in [
        (CounterType::RAWCOUNT, 0),
        (CounterType::RAWCOUNT, 16),
        (CounterType::LARGE_RAWCOUNT, 12),
        (CounterType::RAWCOUNT, u32::MAX),
        (CounterType::TEXT, 8),
        (CounterType::NODATA, 8),
        (CounterType::HISTOGRAM, 8),
        // A multi timer.
        (CounterType(0x2241_0500), 8),
        (CounterType(0x1234_5678), 8),
    ] {
        let bytes = block(&[Object::single(4, words(&[1, 2])).counter(18, kind, offset)]);
        let block = Block::parse(&bytes).unwrap();
        let object = block.object(&names, "Memory").unwrap().unwrap();
        let counter = object.counter(&names, "Bytes").unwrap();
        let row = object.row().unwrap().unwrap();
        assert!(row.sample(&counter).is_none(), "{kind:?} at {offset}");
    }
}

#[test]
fn parents_unique_numbers_and_code_pages() {
    let names = names();
    let mut thread = instance("1", Vec::new());
    thread.parent = (230, 1);
    thread.unique_id = 42;
    let narrow = Instance {
        name: b"caf\xe9\0junk".to_vec(),
        ..instance("", Vec::new())
    };
    let bytes = block(&[
        Object::instanced(
            230,
            vec![instance("idle", Vec::new()), instance("häst 𝄞", Vec::new())],
        ),
        Object::instanced(20, vec![thread]),
        Object::instanced(10, vec![narrow]).code_page(1252),
    ]);
    let block = Block::parse(&bytes).unwrap();
    let object = |name| block.object(&names, name).unwrap().unwrap();
    let thread = object("Thread").instances().next().unwrap().unwrap();
    assert_eq!(thread.unique_id, Some(42));
    assert_eq!(
        thread.parent,
        Some(Parent {
            object: 230,
            position: 1
        })
    );
    let process = object("Process").instances().nth(1).unwrap().unwrap();
    assert_eq!(process.name, "häst 𝄞");
    let narrow = object("Disk").instances().next().unwrap().unwrap();
    assert_eq!(narrow.name, "café");
}

#[test]
fn a_cut_block_gives_what_is_whole_and_then_an_error() {
    let bytes = disks();
    let names = names();
    let cut = &bytes[..bytes.len() - 1];
    let block = Block::parse(cut).unwrap();
    let objects: Vec<_> = block.objects().collect();
    assert_eq!(objects.len(), 2);
    assert!(objects[0].is_ok());
    assert_eq!(objects[1].as_ref().unwrap_err(), &Error::Object);
    assert!(block.object(&names, "Disk").unwrap().is_some());
    assert_eq!(block.object(&names, "Memory").unwrap_err(), Error::Object);
}

#[test]
fn a_bad_instance_ends_the_instances() {
    let mut bytes = block(&[Object::instanced(
        10,
        vec![instance("a", words(&[1])), instance("b", words(&[2]))],
    )]);
    // The counter block of the first instance says that it is longer than the object.
    let first = bytes.len() - 2 * (32 + 16) + 32;
    assert_eq!(bytes[first], 16);
    bytes[first..first + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    let block = Block::parse(&bytes).unwrap();
    let object = block.objects().next().unwrap().unwrap();
    let rows: Vec<_> = object.instances().collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(*rows[0].as_ref().unwrap_err(), Error::CounterBlock);
}

#[test]
fn not_a_data_block() {
    let good = disks();
    assert_eq!(Block::parse(&[]).unwrap_err(), Error::Header);
    assert_eq!(Block::parse(&good[..87]).unwrap_err(), Error::Header);
    for offset in [0, 8, 24] {
        let mut bad = good.clone();
        bad[offset] = 0;
        assert_eq!(Block::parse(&bad).unwrap_err(), Error::Header, "{offset}");
    }
}

/// Reads all that a user can read.
fn walk(bytes: &[u8], names: &Names) {
    let Ok(block) = Block::parse(bytes) else {
        return;
    };
    for object in block.objects().flatten() {
        let counters: Vec<_> = object.counters().collect();
        object.columns(names, ["Bytes", "Latency"]);
        let rows = object.instances().flatten().map(|i| {
            i.name.to_string();
            i.row
        });
        for row in rows.chain(object.row().ok().flatten()) {
            for counter in &counters {
                if let Some(sample) = row.sample(counter) {
                    sample.value(Some(&sample));
                }
            }
        }
    }
}

#[test]
fn damaged_input_never_panics() {
    let good = disks();
    let names = names();
    for length in 0..=good.len() {
        walk(&good[..length], &names);
    }
    for offset in 0..good.len() {
        for value in [0, 1, 0x7f, 0xff] {
            let mut bad = good.clone();
            bad[offset] = value;
            walk(&bad, &names);
        }
    }
    for offset in (0..good.len() - 4).step_by(4) {
        for value in [u32::MAX, i32::MAX as u32, 0x8000_0000] {
            let mut bad = good.clone();
            bad[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            walk(&bad, &names);
        }
    }
}

#[test]
fn name_table() {
    let names = names();
    assert_eq!(names.name(12), Some("Reads/sec"));
    assert_eq!(names.number("Reads/sec"), Some(12));
    assert_eq!(names.name(13), None);
    assert!(names.is_english());

    let odd = Names::parse(&multi_sz(&[
        ("900", "Twice"),
        ("x", "bad number"),
        ("8", ""),
        ("6", "Twice"),
        ("", ""),
        ("5", "after the end"),
    ]));
    assert_eq!(odd.name(900), Some("Twice"));
    assert_eq!((odd.name(8), odd.name(5)), (None, None));
    assert_eq!(odd.number("Twice"), Some(6));
    assert!(!odd.is_english());

    let good = multi_sz(&[("2", "System"), ("4", "Memory")]);
    for length in 0..good.len() {
        let cut = Names::parse(&good[..length]);
        // A name without its terminator is not taken.
        assert!(cut.name(4).is_none_or(|n| n == "Memory"), "{length}");
    }
    assert_eq!(Names::parse(&[]).name(2), None);
}
