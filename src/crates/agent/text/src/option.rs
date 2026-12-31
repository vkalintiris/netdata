// SPDX-License-Identifier: GPL-3.0-or-later
//! Values of options, as `inicfg` reads them.

/// `inicfg_test_boolean_value()`: everything but these words is false.
pub fn boolean(value: &str) -> bool {
    ["yes", "true", "on", "auto", "on demand"]
        .iter()
        .any(|word| value.eq_ignore_ascii_case(word))
}
