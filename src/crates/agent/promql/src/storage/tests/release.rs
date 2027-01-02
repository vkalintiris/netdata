// SPDX-License-Identifier: GPL-3.0-or-later
//! Samples that the caller gives up.

use super::*;

// ---- release

#[test]
fn a_release_before_a_hole_keeps_the_page_after_it() {
    let fake = Fake::start();
    let pages = vec![page(10, 10, None, &[1.0, 2.0]), page(60, 10, None, &[3.0])];
    metric(&fake, false).set_pages(0, pages);
    let mut cursor = cursor(&fake, 100, false);
    let stop = Stop::never();
    assert_eq!(read(&mut cursor, 25).len(), 2);
    cursor.release(26_001, &stop).unwrap();
    cursor.release(27_001, &stop).unwrap();
    assert_eq!(read(&mut cursor, 100), [(30, None), (60, Some(3.0))]);
}

#[test]
fn a_release_into_a_hole_leaves_the_rest_of_it_out() {
    let fake = Fake::start();
    let pages = vec![page(10, 10, None, &[1.0, 2.0]), page(60, 10, None, &[3.0])];
    metric(&fake, false).set_pages(0, pages);
    let mut cursor = cursor(&fake, 100, false);
    assert_eq!(read(&mut cursor, 25).len(), 2);
    cursor.release(45_000, &Stop::never()).unwrap();
    assert_eq!(read(&mut cursor, 100), [(60, Some(3.0))]);
    assert_eq!(replayed(&mut cursor, 45, 100), [(60, Some(3.0))]);
}

#[test]
fn a_release_directly_after_the_last_sample_opens_no_page() {
    let fake = Fake::start();
    let pages = vec![page(10, 1, None, &[1.0; 5]), page(15, 1, None, &[2.0; 5])];
    metric(&fake, false).set_pages(0, pages);
    let mut cursor = cursor(&fake, 100, false);
    let stop = Stop::never();
    for _ in 0..5 {
        assert!(matches!(cursor.next(99_000, &stop), Ok(Next::Sample(_))));
    }
    cursor.release(14_001, &stop).unwrap();
    assert_eq!(cursor.usage().pages[0], 1);
    assert_eq!(read(&mut cursor, 100).len(), 5);
}

#[test]
fn a_release_before_the_first_read_gives_up_its_samples() {
    let fake = Fake::start();
    metric(&fake, false).set_samples(&[(1, Some(1.0)), (2, Some(2.0))]);
    let mut cursor = cursor(&fake, 9, false);
    cursor.release(1001, &Stop::never()).unwrap();
    assert_eq!(read(&mut cursor, 9), [(2, Some(2.0))]);
}

#[test]
fn a_sample_that_is_given_up_with_its_return_is_told_before_the_next_call() {
    let calls: [fn(&mut Cursor<FakeAgent>, &Stop<'_>); 3] = [
        |cursor, stop| assert_eq!(cursor.replay(8001, stop), Ok(())),
        |cursor, stop| assert_eq!(cursor.release(8500, stop), Ok(())),
        |cursor, stop| while cursor.next(99_000, stop) != Ok(Next::End) {},
    ];
    for (at, call) in calls.into_iter().enumerate() {
        let fake = Fake::start();
        metric(&fake, false).set_pages(0, vec![page(1, 1, None, &[1.0; 20])]);
        let mut cursor = cursor(&fake, 99, false);
        let stop = Stop::never();
        let mut released = 0;
        while let Next::Sample(sample) = cursor.next_releasing(8000, &stop).unwrap() {
            released += usize::from(cursor.is_window_empty());
            if !cursor.is_window_empty() {
                cursor.release(sample.time_ms + 1, &stop).unwrap();
            }
        }
        assert_eq!((released, fake.kept_from()), (7, vec![2]));
        // The window is empty, so a replay has nothing.
        assert_eq!(cursor.replay_next(9000, &stop), Err(CursorError::NoReplay));
        call(&mut cursor, &stop);
        assert_eq!(fake.kept_from(), [9], "call {at}");
    }
}
