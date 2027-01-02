// SPDX-License-Identifier: GPL-3.0-or-later
//! The time that a cursor is asked for, and what the other cursors of its group learn from it.

use super::*;

#[test]
fn the_asked_time_can_go_back_to_the_last_sample() {
    let fake = Fake::start();
    let stop = Stop::never();
    for counter in [false, true] {
        forty(&fake, counter);
        // The samples that are read with a far time, before the near one: in the first call and in the middle of a run.
        for far in [1, 2, 7] {
            for release in [false, true] {
                let mut cursor = cursor(&fake, 99, counter);
                let mut samples = Vec::new();
                for _ in 1..=far {
                    let Next::Sample(sample) = cursor.next(99_000, &stop).unwrap() else {
                        panic!("a sample is missing after {samples:?}");
                    };
                    samples.push((sample.time_ms / 1000, sample.value));
                }
                assert_eq!(cursor.next(far * 1000, &stop), Ok(Next::Later));
                assert_eq!(cursor.next(far * 1000 + 999, &stop), Ok(Next::Later));
                if release {
                    cursor.release(far * 1000, &stop).unwrap();
                    assert_eq!(
                        replayed(&mut cursor, far, 99),
                        forty_samples(counter, far, far)
                    );
                } else {
                    assert_eq!(replayed(&mut cursor, 1, 99), samples);
                }
                samples.extend(read(&mut cursor, far + 2));
                samples.extend(read(&mut cursor, 40));
                assert_eq!(samples, forty_samples(counter, 1, 40));
                assert_eq!(cursor.usage().points[0], 40);
            }
        }
    }
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "before the end of its window: 4999 before 5000")]
fn the_asked_time_must_not_be_before_the_window_ends() {
    let fake = Fake::start();
    forty(&fake, false);
    let mut cursor = cursor(&fake, 99, false);
    read(&mut cursor, 5);
    let _ = cursor.next(4999, &Stop::never());
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "a replay is asked for less than before: 2000 after 3000")]
fn the_asked_time_of_a_replay_must_not_go_back() {
    let fake = Fake::start();
    forty(&fake, false);
    let mut cursor = cursor(&fake, 99, false);
    read(&mut cursor, 5);
    cursor.replay(1000, &Stop::never()).unwrap();
    cursor.replay_next(3000, &Stop::never()).unwrap();
    let _ = cursor.replay_next(2000, &Stop::never());
}

#[test]
fn others_know_where_a_cursor_is_when_they_read() {
    let fake = Fake::start();
    two_tiers(
        &fake,
        false,
        vec![page(61, 1, None, &[1.0; 5]), page(66, 1, None, &[1.0; 5])],
    );
    let series = open(&fake, &request(1, 99, false));
    let group = ReadGroup::new(&fake.agent());
    let mut first = series.cursor(&group, options(1, 99));
    let mut second = series.cursor(&group, options(1, 99));
    let mut early = series.cursor(&group, options(1, 60));
    read(&mut early, 60);
    // The coarse tier is read, so what comes next is the finer one.
    read(&mut first, 60);
    read(&mut second, 99);
    let done = u32::MAX;
    assert_eq!(
        fake.read_ahead(),
        [
            [0, 0, 0],
            [0, 0, done],
            [1, 0, done],
            [1, 0, done],
            [1, 1, done],
            [1, 1, done],
        ]
    );
}

#[test]
fn others_know_it_when_a_read_goes_on_in_the_next_tier() {
    let fake = Fake::start();
    two_tiers(&fake, true, vec![page(61, 1, None, &[1.0; 5])]);
    // The counter is added up from the first slot, so one call reads through the coarse tier.
    let mut cursor = cursor_from(&fake, 61, 99, true);
    assert!(matches!(
        cursor.next(61_000, &Stop::never()),
        Ok(Next::Sample(_))
    ));
    assert_eq!(fake.read_ahead(), [[0], [1]]);
}

#[test]
fn others_know_it_after_the_last_sample_of_a_tier() {
    let fake = Fake::start();
    two_tiers(&fake, false, vec![page(61, 1, None, &[1.0; 5])]);
    let series = open(&fake, &request(1, 99, false));
    let group = ReadGroup::new(&fake.agent());
    let [mut first, mut second] = [(); 2].map(|()| series.cursor(&group, options(1, 99)));
    let stop = Stop::never();
    for _ in 1..=6 {
        first.next(99_000, &stop).unwrap();
    }
    second.next(99_000, &stop).unwrap();
    assert_eq!(fake.read_ahead(), [[0, 0], [1, 0]]);
}

#[test]
fn the_ends_of_a_window_are_in_the_tiers_of_its_first_and_last_sample() {
    let fake = Fake::start();
    two_tiers(&fake, false, vec![page(61, 1, None, &[1.0; 5])]);
    let series = open(&fake, &request(1, 99, false));
    let options = CursorOptions {
        pin_window: false,
        ..options(1, 99)
    };
    let mut cursor = series.cursor(&ReadGroup::new(&fake.agent()), options);
    read(&mut cursor, 62);
    cursor.release(61_000, &Stop::never()).unwrap();
    assert_eq!(fake.ends(), [(0, 0), (0, 1), (1, 1)]);
}

#[test]
fn others_do_not_read_for_a_cursor_that_is_done() {
    let ends: [fn(&mut Cursor<FakeAgent>, &Stop<'_>); 2] = [
        |cursor, stop| assert_eq!(cursor.release(5001, stop), Ok(())),
        |cursor, stop| assert_eq!(cursor.next(5000, stop), Err(CursorError::Read)),
    ];
    for (at, end) in ends.into_iter().enumerate() {
        let fake = Fake::start();
        let mut slots = page(1, 1, None, &[1.0; 9]);
        slots.slots[2].bad = at == 1;
        metric(&fake, false).set_pages(0, vec![slots]);
        let series = open(&fake, &request(1, 9, false));
        let group = ReadGroup::new(&fake.agent());
        let mut first = series.cursor(&group, options(1, 5));
        let mut second = series.cursor(&group, options(1, 9));
        assert_eq!(read(&mut first, 2).len(), 2);
        end(&mut first, &Stop::never());
        assert_eq!(read(&mut second, 2).len(), 2);
        assert_eq!(fake.read_ahead(), [[0, 0], [u32::MAX, 0]], "end {at}");
    }
}
