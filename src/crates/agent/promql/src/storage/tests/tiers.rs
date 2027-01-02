// SPDX-License-Identifier: GPL-3.0-or-later
//! Coarse tiers, and the choice of one.

use super::*;

#[test]
fn the_last_coarse_slot_serves_its_complete_interval() {
    let fake = Fake::start();
    two_tiers(&fake, true, vec![page(55, 1, None, &[1.0; 8])]);
    let mut cursor = cursor(&fake, 99, true);
    let expected = [
        (10, 10.0),
        (20, 20.0),
        (30, 30.0),
        (40, 40.0),
        (50, 50.0),
        (60, 60.0),
        (61, 61.0),
        (62, 62.0),
    ];
    assert_eq!(read(&mut cursor, 99), numbers(&expected));
    assert_eq!(cursor.usage().points[..2], [2, 6]);
    assert_eq!(replayed(&mut cursor, 1, 99), numbers(&expected));
    // The coarse slot is read from its page again.
    assert_eq!(cursor.usage().points[..2], [2, 7]);
}

#[test]
fn a_coarse_slot_that_is_only_looked_at_is_not_added() {
    let fake = Fake::start();
    two_tiers(&fake, true, vec![page(55, 1, None, &[1.0; 8])]);
    let mut cursor = cursor(&fake, 99, true);
    let stop = Stop::never();
    assert_eq!(read(&mut cursor, 50).len(), 5);
    for until in [52, 55, 59] {
        assert_eq!(cursor.next(until * 1000, &stop), Ok(Next::Later));
    }
    assert_eq!(cursor.usage().folds, 5);
    assert_eq!(read(&mut cursor, 60), numbers(&[(60, 60.0)]));
    assert_eq!(cursor.usage().folds, 6);
    // And the same for a replay.
    cursor.replay(50_000, &stop).unwrap();
    let mut again = Vec::new();
    for until in [55, 59, 60] {
        while let Next::Sample(sample) = cursor.replay_next(until * 1000, &stop).unwrap() {
            again.push((sample.time_ms / 1000, sample.value));
        }
    }
    assert_eq!(again, numbers(&[(50, 50.0), (60, 60.0)]));
}

#[test]
fn a_coarse_slot_without_a_value_leaves_its_interval_to_the_finer_tier() {
    let fake = Fake::start();
    two_tiers(&fake, true, vec![page(55, 1, None, &[1.0; 8])]);
    let mut coarse = page(10, 10, None, &[1.0; 6]);
    coarse.slots[5] = StoredSlot::empty();
    let metric = fake
        .host("host")
        .context("context")
        .instance("chart")
        .metric("metric");
    metric.set_pages(1, vec![coarse]);
    let samples = read(&mut cursor(&fake, 99, true), 99);
    assert_eq!(samples[4..6], numbers(&[(50, 50.0), (55, 51.0)]));
    assert_eq!(samples.len(), 5 + 8);
}

#[test]
fn a_hole_inside_the_last_coarse_slot_gives_no_sample() {
    let fake = Fake::start();
    let fine = vec![page(52, 1, None, &[1.0; 4]), page(58, 1, None, &[1.0; 6])];
    two_tiers(&fake, true, fine);
    let samples = read(&mut cursor(&fake, 99, true), 99);
    let expected = [(60, 60.0), (61, 61.0), (62, 62.0), (63, 63.0)];
    assert_eq!(samples[5..], numbers(&expected));
}

#[test]
fn a_request_chooses_the_tier() {
    let fake = Fake::start();
    let metric = metric(&fake, false);
    metric.set_pages(1, vec![page(10, 10, None, &[1.0; 6])]);
    metric.set_pages(0, vec![page(1, 1, None, &[1.0; 65])]);
    let points = |tier, resolution| {
        let request = SeriesRequest {
            tier,
            resolution,
            ..request(1, 99, false)
        };
        let series = try_open(&fake, &request).unwrap()?;
        let mut cursor = series.cursor(&ReadGroup::new(&fake.agent()), options(1, 99));
        read(&mut cursor, 99);
        Some(cursor.usage().points[..2].to_vec())
    };
    let coarse = |max_cadence_s, fine_tail| {
        Some(Resolution {
            max_cadence_s,
            last_ms: 65_000,
            fine_tail,
        })
    };
    assert_eq!(points(None, None), Some(vec![65, 0]));
    assert_eq!(points(Some(0), None), Some(vec![65, 0]));
    assert_eq!(points(Some(1), None), Some(vec![0, 6]));
    assert_eq!(points(Some(2), None), None);
    assert_eq!(points(Some(u32::MAX), None), None);
    assert_eq!(points(None, coarse(9, true)), Some(vec![65, 0]));
    assert_eq!(points(None, coarse(10, true)), Some(vec![5, 6]));
}

#[test]
fn a_slot_that_cannot_be_added_is_in_the_usage() {
    let fake = Fake::start();
    let mut slots = page(1, 1, None, &[1.0; 3]);
    // A sum of no samples.
    slots.slots[2].count = 0;
    metric(&fake, true).set_pages(0, vec![slots]);
    let mut cursor = cursor(&fake, 9, true);
    assert_eq!(read(&mut cursor, 2).len(), 2);
    assert_eq!(cursor.next(9000, &Stop::never()), Err(CursorError::Read));
    let usage = cursor.usage();
    assert_eq!((usage.points[0], usage.folds), (3, 3));
}

#[test]
fn a_run_before_a_slot_that_cannot_be_added_leaves_the_sum_before_it() {
    let fake = Fake::start();
    let mut slots = page(1, 1, None, &[1.0; 5]);
    // The counter begins again, and then there is a sum of no samples.
    slots.slots[3].reset = true;
    slots.slots[3].count = 0;
    metric(&fake, true).set_pages(0, vec![slots]);
    let series = open(&fake, &request(1, 9, true));
    let group = ReadGroup::new(&fake.agent());
    let stop = Stop::never();
    let mut cursor = series.cursor(&group, options(1, 9));
    let samples = [(1, Some(1.0)), (2, Some(2.0)), (3, Some(3.0))];
    assert_eq!(read(&mut cursor, 3), samples);
    assert_eq!(cursor.next(9000, &stop), Err(CursorError::Read));

    // A cursor cannot show the sum itself: its next slot is the one that fails.
    let mut readers = Readers::new(series, group, 9, false, false);
    assert_eq!(readers.open(0, &stop), Ok(()));
    let page = readers.next_page(0, 1, &stop);
    assert!(matches!(page, Ok(Found::Page(_))));
    let mut counter = SeriesCounter {
        value: 0.0,
        started: false,
    };
    let first = readers.slot(0, 0, Some(&mut counter), &stop);
    assert!(first.is_ok_and(|slot| slot.value == 1.0));
    let mut run = Run::default();
    let more = readers.read_values(0, 1, 9, Some(&mut counter), &mut run);
    assert!(more.is_ok());
    assert_eq!((run.len(), counter.value), (2, 3.0));
    assert_eq!(readers.sum_after_run(), 3.0);
    let failed = readers.slot(0, 3, Some(&mut counter), &stop);
    assert!(matches!(failed, Err(SlotError::Add(_))));
}
