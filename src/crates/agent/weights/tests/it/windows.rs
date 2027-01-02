// SPDX-License-Identifier: GPL-3.0-or-later
//! From the times of a request to the windows that are compared.

use nd_weights::{Method, Request, Windows};

use crate::{NOW, fixture::BASE, request};

/// The windows C answered for these parameters, as distances from its clock.
#[test]
fn relative_times_give_the_windows_of_c() {
    let cases = [
        ((-60, -30, -500, 0, 100), (-90, -31, 100, -562, -90, 800)),
        ((0, 0, 0, 0, 0), (-600, -1, 500, -1199, -600, 500)),
        (
            (-600, -100, -200, -50, 0),
            (-700, -101, 500, -1349, -750, 500),
        ),
        ((100, -10, 0, 0, 0), (-110, -11, 500, -902, -110, 4000)),
    ];
    for ((after, before, baseline_after, baseline_before, points), c) in cases {
        let mut request = Request::new(Method::Ks2, after, before, NOW);
        request.baseline_after = baseline_after;
        request.baseline_before = baseline_before;
        request.points = points;
        let w = Windows::new(&request).unwrap();
        let b = w.baseline.unwrap();
        let ours = (
            w.highlight.after - NOW,
            w.highlight.before - NOW,
            w.points,
            b.span.after - NOW,
            b.span.before - NOW,
            w.points << b.shifts,
        );
        assert_eq!(ours, c);
        assert!(w.relative);
    }
}

#[test]
fn methods_without_a_baseline_keep_the_points_asked() {
    let w = Windows::new(&request(Method::Value)).unwrap();
    assert_eq!((w.points, w.baseline, w.relative), (0, None, false));
}

#[test]
fn a_context_needs_data_in_every_window() {
    let w = Windows::new(&request(Method::Volume)).unwrap();
    // highlight 2400..2700, baseline 1200..2400
    assert!(w.covered_by(BASE, BASE + 3000, false));
    assert!(!w.covered_by(BASE + 2500, BASE + 3000, false));
    assert!(!w.covered_by(BASE, BASE + 2000, false));
    assert!(w.covered_by(BASE, BASE + 2000, true));
}
