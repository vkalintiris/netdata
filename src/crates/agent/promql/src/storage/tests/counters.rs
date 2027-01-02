// SPDX-License-Identifier: GPL-3.0-or-later
//! Counters.

use super::*;

// ---- counters

#[test]
fn a_counter_has_the_same_values_wherever_a_cursor_starts() {
    let fake = Fake::start();
    let pages = vec![
        page(1, 1, None, &[1.0, 2.0, 3.0]),
        page(4, 1, Some(100.0), &[4.0, 5.0]),
    ];
    metric(&fake, true).set_pages(0, pages);
    let all = numbers(&[(1, 1.0), (2, 3.0), (3, 6.0), (4, 10.0), (5, 15.0)]);
    for start in 1..=5 {
        let mut cursor = cursor_from(&fake, start, 5, true);
        let rest = &all[start as usize - 1..];
        assert_eq!(read(&mut cursor, 5), rest, "from {start}");
        assert_eq!(replayed(&mut cursor, start, 5), rest, "from {start} again");
    }
}

#[test]
fn a_counter_starts_with_what_a_new_page_says_and_restarts_at_a_reset() {
    let fake = Fake::start();
    let mut first = page(1, 1, Some(100.0), &[1.0, 2.0, 3.0]);
    first.slots[2].reset = true;
    metric(&fake, true).set_pages(0, vec![first]);
    let expected = numbers(&[(1, 101.0), (2, 103.0), (3, 3.0)]);
    assert_eq!(read(&mut cursor(&fake, 9, true), 9), expected);
}

#[test]
fn an_old_counter_that_goes_down_goes_up_when_asked() {
    let fake = Fake::start();
    metric(&fake, true).set_samples(&[(1, Some(5.0)), (2, Some(-2.0))]);
    let series = open(&fake, &request(1, 9, true));
    let group = ReadGroup::new(&fake.agent());
    for (absolute, last) in [(false, 3.0), (true, 7.0)] {
        let options = CursorOptions {
            absolute,
            ..options(1, 9)
        };
        let mut cursor = series.cursor(&group, options);
        assert_eq!(read(&mut cursor, 9), numbers(&[(1, 5.0), (2, last)]));
    }
}
