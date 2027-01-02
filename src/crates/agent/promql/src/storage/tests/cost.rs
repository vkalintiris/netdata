// SPDX-License-Identifier: GPL-3.0-or-later
//! How often the storage is read, and what is counted as used.

use super::*;

// ---- work, and the ends of the handles

#[test]
fn the_usage_is_right_after_each_sample() {
    let fake = Fake::start();
    for counter in [false, true] {
        let pages = vec![
            page(1, 1, Some(0.0), &[1.0; 5]),
            page(6, 1, Some(0.0), &[1.0; 5]),
        ];
        metric(&fake, counter).set_pages(0, pages);
        let mut cursor = cursor(&fake, 99, counter);
        for at in 1..=10 {
            assert!(matches!(
                cursor.next(99_000, &Stop::never()),
                Ok(Next::Sample(_))
            ));
            let usage = cursor.usage();
            assert_eq!(usage.points[0], at);
            assert_eq!(usage.folds, if counter { at } else { 0 });
            assert_eq!(usage.pages[0], if at <= 5 { 1 } else { 2 });
            assert_eq!((usage.readers, usage.replayed), (1, 0));
        }
        // A replay begins to read where the window does.
        replayed(&mut cursor, 8, 99);
        let usage = cursor.usage();
        assert_eq!((usage.points[0], usage.replayed), (10, 10));
    }
}

#[test]
fn cursors_of_a_group_can_take_turns_at_each_sample() {
    let fake = Fake::start();
    for counter in [false, true] {
        forty(&fake, counter);
        let series = open(&fake, &request(1, 99, counter));
        let group = ReadGroup::new(&fake.agent());
        let stop = Stop::never();
        let mut cursors = [(); 3].map(|()| series.cursor(&group, options(1, 99)));
        for cursor in &mut cursors {
            read(cursor, 5);
            cursor.replay(1000, &stop).unwrap();
        }
        let mut samples = vec![Vec::new(); 3];
        for _ in 6..=40 {
            for (cursor, samples) in cursors.iter_mut().zip(&mut samples) {
                // The replay is between the samples of `next` too.
                cursor.replay_next(99_000, &stop).unwrap();
                let Ok(Next::Sample(sample)) = cursor.next(99_000, &stop) else {
                    panic!("a sample is missing after {samples:?}");
                };
                samples.push((sample.time_ms / 1000, sample.value));
            }
        }
        for (cursor, samples) in cursors.iter().zip(samples) {
            assert_eq!(samples, forty_samples(counter, 6, 40));
            let usage = cursor.usage();
            assert_eq!((usage.points[0], usage.replayed), (40, 35));
            assert_eq!(usage.folds, if counter { 75 } else { 0 });
        }
    }
}

/// To give back what was read ahead, the reader decodes the page again. At each sample that costs far more than it
/// saves, and the answers are the same: only this test sees it.
#[test]
fn no_way_of_reading_decodes_a_page_again_and_again() {
    const SLOTS: i64 = 1000;
    type Way = fn(&mut [Cursor<FakeAgent>; 2], &Stop<'_>);
    fn each(
        cursor: &mut Cursor<FakeAgent>,
        stop: &Stop<'_>,
        mut then: impl FnMut(&mut Cursor<FakeAgent>, i64),
    ) {
        while let Next::Sample(sample) = cursor.next(9_999_000, stop).unwrap() {
            then(cursor, sample.time_ms);
        }
    }
    // The number says how often the page may be decoded. It has the slots that the way itself reads again.
    let ways: [(&str, Way, u64); 9] = [
        ("all", |[one, _], stop| each(one, stop, |_, _| ()), 1),
        (
            // As a range query over many series: all are asked for their first sample before the steps begin.
            "the first sample of two cursors, then steps in turns",
            |cursors, stop| {
                for cursor in &mut *cursors {
                    cursor.next(9_999_000, stop).unwrap();
                }
                for step in 1..=SLOTS / 15 + 1 {
                    for cursor in &mut *cursors {
                        while let Next::Sample(_) = cursor.next(step * 15_000, stop).unwrap() {}
                    }
                }
            },
            2,
        ),
        (
            "release each sample",
            |[one, _], stop| {
                each(one, stop, |one, time| one.release(time + 1, stop).unwrap());
            },
            1,
        ),
        (
            "release the 61st sample",
            |[one, _], stop| {
                each(one, stop, |one, time| {
                    one.release(time - 60_000, stop).unwrap()
                });
            },
            2,
        ),
        (
            "release each, two cursors in turns",
            |[one, two], stop| {
                each(one, stop, |_, time| {
                    two.next(9_999_000, stop).unwrap();
                    two.release(time + 1, stop).unwrap();
                });
            },
            2,
        ),
        (
            "replay all",
            |[one, _], stop| {
                each(one, stop, |_, _| ());
                one.replay(1000, stop).unwrap();
                while one.replay_next(9_999_000, stop).unwrap() != Next::End {}
            },
            2,
        ),
        (
            "replay, two cursors in turns",
            |[one, two], stop| {
                each(one, stop, |_, _| ());
                each(two, stop, |_, _| ());
                one.replay(1000, stop).unwrap();
                two.replay(1000, stop).unwrap();
                while one.replay_next(9_999_000, stop).unwrap() != Next::End {
                    two.replay_next(9_999_000, stop).unwrap();
                }
            },
            4,
        ),
        (
            "replay the last sample and release it",
            |[one, _], stop| {
                each(one, stop, |one, time| {
                    one.replay(time, stop).unwrap();
                    one.replay_next(time, stop).unwrap();
                    one.release(time + 1, stop).unwrap();
                });
            },
            2,
        ),
        (
            "replay ten samples and release the first",
            |[one, _], stop| {
                each(one, stop, |one, time| {
                    one.replay((time - 9000).max(1000), stop).unwrap();
                    while one.replay_next(time, stop).unwrap() != Next::End {}
                    one.release(time - 9000, stop).unwrap();
                });
            },
            13,
        ),
    ];
    let fake = Fake::start();
    for counter in [false, true] {
        let start = counter.then_some(0.0);
        let values = [1.0; SLOTS as usize];
        metric(&fake, counter).set_pages(0, vec![page(1, 1, start, &values)]);
        let series = open(&fake, &request(1, SLOTS, counter));
        for (name, way, most) in ways {
            let group = ReadGroup::new(&fake.agent());
            let mut cursors = [(); 2].map(|()| series.cursor(&group, options(1, SLOTS)));
            way(&mut cursors, &Stop::never());
            let decoded = fake.decoded();
            assert!(decoded <= most * SLOTS as u64 + 100, "{name}: {decoded}");
        }
    }
}

#[test]
fn what_is_read_ahead_and_not_returned_does_not_count() {
    let fake = Fake::start();
    let stop = Stop::never();
    for counter in [false, true] {
        forty(&fake, counter);
        let mut cursor = cursor(&fake, 99, counter);
        for _ in 1..=20 {
            cursor.next(99_000, &stop).unwrap();
        }
        assert_eq!(cursor.usage().points[0], 20);
        for _ in 1..=2 {
            cursor.replay(1000, &stop).unwrap();
            for _ in 1..=3 {
                cursor.replay_next(99_000, &stop).unwrap();
            }
        }
        let usage = cursor.usage();
        assert_eq!((usage.points[0], usage.replayed), (20, 6));
        assert_eq!(usage.folds, if counter { 26 } else { 0 });
        cursor.release(15_000, &stop).unwrap();
        assert_eq!(
            replayed(&mut cursor, 15, 99),
            forty_samples(counter, 15, 20)
        );
        assert_eq!(read(&mut cursor, 99), forty_samples(counter, 21, 40));
    }
}

#[test]
fn a_release_after_each_sample_does_not_call_the_reader_each_time() {
    let fake = Fake::start();
    let stop = Stop::never();
    for counter in [false, true] {
        forty(&fake, counter);
        let mut cursor = cursor(&fake, 99, counter);
        let calls = || fake.calls("nd_agent_series_trim") + fake.calls("nd_agent_series_release");
        let before = calls();
        while let Next::Sample(sample) = cursor.next(99_000, &stop).unwrap() {
            cursor.release(sample.time_ms + 1, &stop).unwrap();
        }
        // One at the start of the page and two at its end.
        assert!(calls() - before <= 3, "{} calls", calls() - before);
    }
}

#[test]
fn a_release_of_a_gauge_on_its_page_reads_nothing_again() {
    let fake = Fake::start();
    let stop = Stop::never();
    let metric = metric(&fake, false);
    // Inside of the page, after the last second of the cursor, and in a coarse tier.
    for (tier, cadence, release_ms) in [(0, 1, 12_001), (0, 1, 15_500), (1, 10, 12_001)] {
        metric.set_pages(1 - tier, Vec::new());
        metric.set_pages(tier, vec![page(2, cadence, None, &[1.0; 20])]);
        let series = open(&fake, &request(1, 15, false));
        let options = CursorOptions {
            end_ms: 15_900,
            ..options(1, 15)
        };
        let mut cursor = series.cursor(&ReadGroup::new(&fake.agent()), options);
        while cursor.next(15_900, &stop).unwrap() != Next::End {}
        cursor.release(release_ms, &stop).unwrap();
        assert_eq!(cursor.usage().replayed, 0, "tier {tier}, {release_ms}");
    }
}

#[test]
fn a_replay_that_keeps_only_the_ends_lets_its_page_go_at_each_end() {
    let fake = Fake::start();
    let stop = Stop::never();
    forty(&fake, false);
    let series = open(&fake, &request(1, 99, false));
    let options = CursorOptions {
        pin_window: false,
        ..options(1, 99)
    };
    let mut cursor = series.cursor(&ReadGroup::new(&fake.agent()), options);
    read(&mut cursor, 99);
    cursor.replay(1000, &stop).unwrap();
    let stops = || fake.calls("nd_agent_series_replay_stop");
    for until in [3, 7] {
        let before = stops();
        while cursor.replay_next(until * 1000, &stop).unwrap() != Next::End {
            assert_eq!(stops(), before);
        }
        assert_eq!(stops(), before + 1, "until {until}");
    }
}

#[test]
fn handles_may_be_dropped_in_any_order() {
    let fake = Fake::start();
    metric(&fake, false).set_samples(&[(1, Some(1.0))]);
    let series = open(&fake, &request(1, 9, false));
    let group = ReadGroup::new(&fake.agent());
    let mut cursor = series.cursor(&group, options(1, 9));
    drop((group, series));
    assert_eq!(read(&mut cursor, 9), [(1, Some(1.0))]);
}
