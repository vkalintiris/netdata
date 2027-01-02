// SPDX-License-Identifier: GPL-3.0-or-later
//! Expected strings were printed by `format_value_and_unit()` of the C build.

use super::*;

#[test]
fn a_value_with_its_unit_is_shown_as_c_shows_it() {
    let cases: &[(f64, &str, Option<usize>, &str)] = &[
        (0.0, "seconds", None, "now"),
        (90061.0, "seconds", None, "1 day 01:01:01"),
        (61.0, "minutes ago", None, "1h 1m ago"),
        (25.0, "hours", None, "1d 1h"),
        (-1.0, "seconds", None, "undefined"),
        (1.0, "on/off", None, "on"),
        (0.0, "ok/failed", None, "failed"),
        (1234.5, "MiB", None, "1234 MiB"),
        (12.34, "percent", None, "12.3%"),
        (0.00012, "s", None, "0.00012 s"),
        (-0.5, "", None, "-0.5"),
        (2.71875, "requests/s", Some(3), "2.719 requests/s"),
        (f64::NAN, "x", None, "-"),
        (100.0, "", None, "100"),
        (0.0, "MiB", None, "0 MiB"),
        (-0.00000001, "x", None, "-0 x"),
    ];
    for &(value, units, precision, expected) in cases {
        assert_eq!(
            format_value_and_unit(value, units, precision),
            expected.as_bytes(),
            "{value} {units}"
        );
    }
}
