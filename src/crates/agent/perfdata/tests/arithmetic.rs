// SPDX-License-Identifier: GPL-3.0-or-later

//! The counter types, through blocks of two readings.

mod support;

use nd_perfdata::{Block, CounterType as Type, Sample};
use support::*;

/// A reading of `kind`, made by the reader from a block and then given the numbers of the case.
fn sample(kind: Type, value: u64, base: Option<u64>, time: i64) -> Sample {
    let names = names();
    // The base type that goes with the kind decides the width of the base.
    let base_type = match kind {
        Type::LARGE_RAW_FRACTION
        | Type::PRECISION_100NS_TIMER
        | Type::PRECISION_SYSTEM_TIMER
        | Type::PRECISION_OBJECT_TIMER => Type::LARGE_RAW_BASE,
        _ => Type::AVERAGE_BASE,
    };
    let bytes = block(&[Object::single(4, vec![0; 24])
        .counter(18, kind, 8)
        .counter(16, base_type, 16)]);
    let block = Block::parse(&bytes).unwrap();
    let object = block.object(&names, "Memory").unwrap().unwrap();
    let counter = object.counter(&names, "Bytes").unwrap();
    let mut sample = object.row().unwrap().unwrap().sample(&counter).unwrap();
    sample.value = value;
    sample.base = base;
    sample.time = time;
    sample
}

fn over(kind: Type, before: (u64, Option<u64>, i64), now: (u64, Option<u64>, i64)) -> Option<f64> {
    let before = sample(kind, before.0, before.1, before.2);
    sample(kind, now.0, now.1, now.2).value(Some(&before))
}

fn plain(kind: Type, before: (u64, i64), now: (u64, i64)) -> Option<f64> {
    over(kind, (before.0, None, before.1), (now.0, None, now.1))
}

#[test]
fn raw_and_delta() {
    assert_eq!(sample(Type::RAWCOUNT, 7, None, 0).value(None), Some(7.0));
    assert_eq!(
        sample(Type::LARGE_RAWCOUNT_HEX, 1 << 40, None, 0).value(None),
        Some((1u64 << 40) as f64)
    );
    assert_eq!(plain(Type::DELTA, (10, 0), (25, 0)), Some(15.0));
    assert_eq!(plain(Type::LARGE_DELTA, (25, 0), (10, 0)), None);
}

#[test]
fn rates_by_the_three_time_bases() {
    // 100 ticks in a second.
    assert_eq!(
        plain(Type::COUNTER, (100, 1_000), (300, 1_200)),
        Some(100.0)
    );
    assert_eq!(
        plain(Type::BULK_COUNT, (100, 1_000), (300, 1_050)),
        Some(400.0)
    );
    assert_eq!(plain(Type::SAMPLE_COUNTER, (0, 0), (3, 100)), Some(3.0));
    // Queue lengths are accumulated in the units of their clock.
    for kind in [
        Type::QUEUELEN,
        Type::LARGE_QUEUELEN,
        Type::QUEUELEN_100NS,
        Type::OBJ_TIME_QUEUELEN,
    ] {
        assert_eq!(plain(kind, (10, 100), (40, 110)), Some(3.0), "{kind:?}");
    }
    for kind in [Type::COUNTER_TIMER, Type::TIMER_100NS, Type::OBJ_TIME_TIMER] {
        assert_eq!(plain(kind, (10, 100), (35, 200)), Some(25.0), "{kind:?}");
    }
}

#[test]
fn a_clock_that_stays_or_goes_back_gives_nothing() {
    for now in [1_000, 999] {
        assert_eq!(plain(Type::COUNTER, (1, 1_000), (2, now)), None);
        assert_eq!(plain(Type::TIMER_100NS_INV, (1, 1_000), (2, now)), None);
    }
}

#[test]
fn wrap_of_32_bits_and_restarts() {
    let top = u64::from(u32::MAX);
    assert_eq!(plain(Type::COUNTER, (top - 9, 0), (10, 100)), Some(20.0));
    assert_eq!(plain(Type::COUNTER, (1_000, 0), (10, 100)), None);
    assert_eq!(plain(Type::BULK_COUNT, (u64::MAX - 1, 0), (10, 100)), None);
}

#[test]
fn another_type_or_no_earlier_reading_gives_nothing() {
    let now = sample(Type::COUNTER, 10, None, 100);
    assert_eq!(now.value(None), None);
    assert_eq!(now.value(Some(&sample(Type::BULK_COUNT, 1, None, 1))), None);
    assert_eq!(Type::SAMPLE_BASE.formula(), None);
}

#[test]
fn idle_time_turned_into_busy_share() {
    for kind in [Type::TIMER_100NS_INV, Type::COUNTER_TIMER_INV] {
        assert_eq!(plain(kind, (0, 0), (75, 100)), Some(25.0));
        assert_eq!(plain(kind, (0, 0), (101, 100)), Some(0.0));
        assert_eq!(plain(kind, (0, 0), (0, 100)), Some(100.0));
    }
}

#[test]
fn precision_timers_take_their_time_from_the_base() {
    for kind in [
        Type::PRECISION_SYSTEM_TIMER,
        Type::PRECISION_100NS_TIMER,
        Type::PRECISION_OBJECT_TIMER,
    ] {
        assert_eq!(
            over(kind, (10, Some(1 << 33), 0), (20, Some((1 << 33) + 40), 0)),
            Some(25.0)
        );
        assert_eq!(over(kind, (10, Some(5), 0), (20, Some(5), 0)), None);
        assert_eq!(over(kind, (10, Some(5), 0), (20, None, 0)), None);
    }
}

#[test]
fn raw_fractions() {
    for kind in [Type::RAW_FRACTION, Type::LARGE_RAW_FRACTION] {
        assert_eq!(sample(kind, 1, Some(8), 0).value(None), Some(12.5));
        assert_eq!(sample(kind, 1, Some(0), 0).value(None), None);
        assert_eq!(sample(kind, 1, None, 0).value(None), None);
    }
}

#[test]
fn sample_fraction() {
    let kind = Type::SAMPLE_FRACTION;
    assert_eq!(over(kind, (5, Some(10), 0), (8, Some(22), 0)), Some(25.0));
    assert_eq!(over(kind, (5, Some(10), 0), (5, Some(10), 0)), None);
    assert_eq!(over(kind, (5, Some(10), 0), (6, Some(9), 0)), None);
}

#[test]
fn averages_and_their_base() {
    // 300 ticks for 2 operations at 100 ticks in a second.
    let timer = Type::AVERAGE_TIMER;
    assert_eq!(over(timer, (100, Some(5), 0), (400, Some(7), 0)), Some(1.5));
    assert_eq!(
        over(Type::AVERAGE_BULK, (100, Some(5), 0), (400, Some(7), 0)),
        Some(150.0)
    );
    for kind in [timer, Type::AVERAGE_BULK] {
        // No operation completed.
        assert_eq!(over(kind, (100, Some(5), 0), (100, Some(5), 0)), Some(0.0));
        // Moved without an operation, base gone back, base missing, value gone back.
        assert_eq!(over(kind, (100, Some(5), 0), (101, Some(5), 0)), None);
        assert_eq!(over(kind, (100, Some(5), 0), (200, Some(4), 0)), None);
        assert_eq!(over(kind, (100, Some(5), 0), (200, None, 0)), None);
        assert_eq!(over(kind, (100, None, 0), (200, Some(5), 0)), None);
    }
    assert_eq!(
        over(Type::AVERAGE_BULK, (100, Some(5), 0), (50, Some(6), 0)),
        None
    );
    // Both halves wrap at 32 bits, if the time is kept in 4 bytes.
    let top = u64::from(u32::MAX);
    assert_eq!(
        over(timer, (top - 99, Some(top), 0), (100, Some(1), 0)),
        Some(1.0)
    );
}

#[test]
fn elapsed_time() {
    // The object's clock: 7000 ticks, 1000 in a second.
    let names = names();
    let bytes = block(
        &[Object::single(4, 2_000u64.to_le_bytes().to_vec()).counter(18, Type::ELAPSED_TIME, 8)],
    );
    let block = Block::parse(&bytes).unwrap();
    let object = block.object(&names, "Memory").unwrap().unwrap();
    let counter = object.counter(&names, "Bytes").unwrap();
    let mut up = object.row().unwrap().unwrap().sample(&counter).unwrap();
    assert_eq!(up.value(None), Some(5.0));
    let wall = up.on_wall_clock(block.clocks());
    assert_eq!(wall.value(None), Some((TIME_100NS - 2_000) as f64 / 1e7));
    for start in [0, 8_000] {
        up.value = start;
        assert_eq!(up.value(None), None);
    }
}

#[test]
fn an_average_timer_of_8_bytes() {
    let names = names();
    // Its counter block has the time in 8 bytes, though the type says 4, and then the operations.
    let read = |time: u64, operations: u32| {
        let mut values = time.to_le_bytes().to_vec();
        values.extend(words(&[operations]));
        let object = Object::single(4, values)
            .sized_counter(18, Type::AVERAGE_TIMER, 8, 8)
            .counter(16, Type::AVERAGE_BASE, 16);
        let bytes = block(&[object]);
        let block = Block::parse(&bytes).unwrap();
        let object = block.object(&names, "Memory").unwrap().unwrap();
        let counter = object.counter(&names, "Bytes").unwrap();
        object.row().unwrap().unwrap().sample(&counter).unwrap()
    };
    // More ticks than half of 32 bits between two readings.
    let (before, now) = (read(1 << 33, 10), read((1 << 33) + 3_000_000_000, 40));
    assert_eq!(now.value(Some(&before)), Some(1_000_000.0));
    assert_eq!(before.value(Some(&now)), None);
}
