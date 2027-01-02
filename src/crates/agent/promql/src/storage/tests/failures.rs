// SPDX-License-Identifier: GPL-3.0-or-later
//! Errors and stops.

use super::*;

// ---- failures

const IO: ReadError = ReadError {
    cause: ReadCause::Io,
    system_errno: 5,
    file: 1,
    block: 2,
    slot: 3,
};

#[test]
fn a_series_can_have_no_data_or_fail_to_open() {
    let fake = Fake::start();
    let metric = metric(&fake, false);
    assert!(try_open(&fake, &request(1, 9, false)).unwrap().is_none());
    metric.set_samples(&[(5, Some(1.0))]);
    assert!(try_open(&fake, &request(1, 4, false)).unwrap().is_none());
    assert!(try_open(&fake, &request(9, 1, false)).unwrap().is_none());
    fake.fail_open(Some(IO));
    assert_eq!(try_open(&fake, &request(1, 9, false)).err(), Some(IO));
}

#[test]
fn a_failed_cursor_stays_failed() {
    let fake = Fake::start();
    let mut slots = page(1, 1, None, &[1.0; 9]);
    slots.slots[4].bad = true;
    metric(&fake, false).set_pages(0, vec![slots]);
    let mut cursor = cursor(&fake, 9, false);
    let stop = Stop::never();
    assert_eq!(read(&mut cursor, 4).len(), 4);
    assert_eq!(cursor.next(9000, &stop), Err(CursorError::Read));
    let error = cursor.error().expect("the cursor failed");
    assert_eq!((error.cause, error.slot), (ReadCause::Payload, 4));
    assert_eq!(cursor.next(9000, &stop), Err(CursorError::Read));
    assert_eq!(cursor.release(3000, &stop), Err(CursorError::Read));
    assert_eq!(cursor.replay(1000, &stop), Err(CursorError::Read));
    assert_eq!(cursor.replay_next(9000, &stop), Err(CursorError::Read));
    assert_eq!(cursor.error(), Some(error));
}

#[test]
fn a_cursor_can_fail_at_its_first_read() {
    let fake = Fake::start();
    metric(&fake, false).set_samples(&[(1, Some(1.0))]);
    fake.fail_read(Some(IO));
    let mut cursor = cursor(&fake, 9, false);
    assert_eq!(cursor.next(9000, &Stop::never()), Err(CursorError::Read));
    assert_eq!(cursor.error(), Some(IO));
}

#[test]
fn a_stop_ends_a_read_and_the_samples_before_it_are_right() {
    let fake = Fake::start();
    let pages = (0..4).map(|at| page(1 + at * 3, 1, None, &[at as f64; 3]));
    metric(&fake, false).set_pages(0, pages.collect());
    let whole = read(&mut cursor(&fake, 12, false), 12);
    let flag = AtomicBool::new(false);
    let stop = Stop::new(&flag, None);
    let mut cursor = cursor(&fake, 12, false);
    let mut samples = Vec::new();
    while let Ok(Next::Sample(sample)) = cursor.next(12_000, &stop) {
        samples.push((sample.time_ms / 1000, sample.value));
        flag.store(samples.len() >= 5, Ordering::Release);
    }
    // The page that is open is read to its end.
    assert_eq!(samples, whole[..6]);
    assert_eq!(cursor.error().unwrap().cause, ReadCause::Cancelled);
    assert_eq!(
        stop.interrupted(),
        Some(crate::stop::Interrupted::Cancelled)
    );
}

#[test]
fn an_error_comes_at_its_sample() {
    let fake = Fake::start();
    let stop = Stop::never();
    for counter in [false, true] {
        let mut page = forty(&fake, counter);
        page.slots[24].bad = true;
        metric(&fake, counter).set_pages(0, vec![page]);
        let mut cursor = cursor(&fake, 99, counter);
        let mut samples = Vec::new();
        while let Ok(Next::Sample(sample)) = cursor.next(99_000, &stop) {
            samples.push((sample.time_ms / 1000, sample.value));
        }
        assert_eq!(samples, forty_samples(counter, 1, 24));
        assert_eq!(cursor.error().map(|error| error.slot), Some(24));
        assert_eq!(cursor.usage().points[0], 24);
    }
}

#[test]
fn a_failed_cursor_repeats_its_error_whatever_it_is_asked() {
    let fake = Fake::start();
    forty(&fake, false);
    let mut cursor = cursor(&fake, 99, false);
    let stop = Stop::never();
    fake.fail_read(Some(IO));
    assert_eq!(cursor.next(99_000, &stop), Err(CursorError::Read));
    assert_eq!(cursor.next(-1000, &stop), Err(CursorError::Read));
}
