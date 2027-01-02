// SPDX-License-Identifier: GPL-3.0-or-later
//! The samples of a series, holes and the ends of a window.

use super::*;

// ---- the way forward

#[test]
fn a_hole_is_one_sample_at_its_first_missing_time() {
    let fake = Fake::start();
    let pages = vec![
        page(10, 10, None, &[1.0, 2.0]),
        page(60, 10, None, &[3.0]),
        // Less than one slot is missing here.
        page(69, 10, None, &[4.0]),
    ];
    metric(&fake, false).set_pages(0, pages);
    let mut cursor = cursor(&fake, 100, false);
    let expected = [
        (10, Some(1.0)),
        (20, Some(2.0)),
        (30, None),
        (60, Some(3.0)),
        (69, Some(4.0)),
    ];
    assert_eq!(read(&mut cursor, 100), expected);
    assert_eq!(replayed(&mut cursor, 1, 100), expected);
}

#[test]
fn a_later_sample_stays_for_the_next_call() {
    let fake = Fake::start();
    let pages = vec![page(10, 10, None, &[1.0, 2.0]), page(60, 10, None, &[3.0])];
    metric(&fake, false).set_pages(0, pages);
    let mut cursor = cursor(&fake, 100, false);
    let never = Stop::never();
    for (until, expected) in [(9, 0), (19, 1), (29, 1), (59, 1)] {
        assert_eq!(read(&mut cursor, until).len(), expected, "until {until}");
        assert_eq!(cursor.next(until * 1000, &never), Ok(Next::Later));
    }
    assert_eq!(read(&mut cursor, 100), [(60, Some(3.0))]);
    assert_eq!(cursor.next(100_000, &never), Ok(Next::End));
}

#[test]
fn the_ends_of_time_are_allowed() {
    let fake = Fake::start();
    metric(&fake, false).set_samples(&[(1, Some(1.0)), (2, Some(2.0))]);
    let request = SeriesRequest {
        start_ms: i64::MIN,
        end_ms: i64::MAX,
        ..request(1, 1, false)
    };
    let options = CursorOptions {
        start_ms: i64::MIN,
        end_ms: i64::MAX,
        ..options(1, 1)
    };
    let stop = Stop::never();
    let mut cursor = open(&fake, &request).cursor(&ReadGroup::new(&fake.agent()), options);
    assert_eq!(cursor.next(i64::MIN, &stop), Ok(Next::Later));
    assert_eq!(read(&mut cursor, 3).len(), 2);
    assert_eq!(cursor.next(i64::MAX, &stop), Ok(Next::End));
    assert_eq!(cursor.replay(i64::MIN, &stop), Ok(()));
    assert!(matches!(
        cursor.replay_next(i64::MAX, &stop),
        Ok(Next::Sample(_))
    ));
    assert_eq!(cursor.release(i64::MAX, &stop), Ok(()));
    assert_eq!(cursor.next(i64::MAX, &stop), Ok(Next::End));
}

#[test]
fn a_cursor_outside_of_its_series_is_empty() {
    let fake = Fake::start();
    metric(&fake, false).set_samples(&[(5, Some(1.0))]);
    let series = open(&fake, &request(1, 5, false));
    let group = ReadGroup::new(&fake.agent());
    for options in [options(6, 9), options(5, 4), options(-9, -1)] {
        let mut cursor = series.cursor(&group, options);
        assert_eq!(read(&mut cursor, 9), [], "{options:?}");
        assert_eq!(cursor.usage(), CursorUsage::default(), "{options:?}");
    }
}
