// SPDX-License-Identifier: GPL-3.0-or-later
//! Samples that are read again.

use super::*;

// ---- replay

#[test]
fn a_replay_goes_on_when_its_end_moves() {
    let fake = Fake::start();
    let slots = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
    for counter in [false, true] {
        metric(&fake, counter).set_pages(0, vec![page(1, 1, Some(0.0), &slots)]);
        for pin_window in [false, true] {
            let series = open(&fake, &request(1, 9, counter));
            let options = CursorOptions {
                pin_window,
                ..options(1, 9)
            };
            let mut cursor = series.cursor(&ReadGroup::new(&fake.agent()), options);
            let all = read(&mut cursor, 6);
            assert_eq!(all.len(), 6);
            let stop = Stop::never();
            cursor.replay(2000, &stop).unwrap();
            let mut again = Vec::new();
            for until in [3, 3, 6] {
                while let Next::Sample(sample) = cursor.replay_next(until * 1000, &stop).unwrap() {
                    again.push((sample.time_ms / 1000, sample.value));
                }
            }
            assert_eq!(
                again,
                all[1..],
                "counter {counter}, pin_window {pin_window}"
            );
        }
    }
}

#[test]
fn a_replay_outside_of_the_window_is_refused() {
    let fake = Fake::start();
    metric(&fake, false).set_pages(0, vec![page(1, 1, None, &[1.0; 9])]);
    let mut cursor = cursor(&fake, 9, false);
    let stop = Stop::never();
    assert_eq!(cursor.replay_next(9000, &stop), Err(CursorError::NoReplay));
    read(&mut cursor, 6);
    cursor.release(3000, &stop).unwrap();
    assert_eq!(cursor.replay(2999, &stop), Err(CursorError::OutsideWindow));
    assert_eq!(cursor.replay(6001, &stop), Err(CursorError::OutsideWindow));
    assert_eq!(cursor.error(), None);
    assert_eq!(replayed(&mut cursor, 3, 9).len(), 4);
    // The release ends the replay.
    cursor.release(4000, &stop).unwrap();
    assert_eq!(cursor.replay_next(9000, &stop), Err(CursorError::NoReplay));
    assert_eq!(read(&mut cursor, 9).len(), 3);
}

#[test]
fn a_replay_before_the_first_read_is_empty() {
    let fake = Fake::start();
    for counter in [false, true] {
        let slots = vec![page(1, 1, Some(0.0), &[1.0; 9])];
        metric(&fake, counter).set_pages(0, slots);
        let mut cursor = cursor_from(&fake, 5, 9, counter);
        assert_eq!(replayed(&mut cursor, 5, 9), []);
        assert_eq!(read(&mut cursor, 9).len(), 5, "counter {counter}");
    }
}

#[test]
fn a_replay_that_is_asked_for_the_time_before_its_start_goes_on_later() {
    let fake = Fake::start();
    let stop = Stop::never();
    for counter in [false, true] {
        let slots = vec![page(10, 10, Some(0.0), &[1.0, 1.0, 1.0])];
        metric(&fake, counter).set_pages(0, slots);
        let mut cursor = cursor(&fake, 99, counter);
        let samples = read(&mut cursor, 99);
        cursor.replay(25_000, &stop).unwrap();
        let before = cursor.replay_next(22_000, &stop);
        assert_eq!(before, Ok(Next::End), "counter {counter}");
        let Ok(Next::Sample(sample)) = cursor.replay_next(99_000, &stop) else {
            panic!("the last sample is in the window");
        };
        assert_eq!((sample.time_ms / 1000, sample.value), samples[2]);
    }
}
