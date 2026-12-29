// SPDX-License-Identifier: GPL-3.0-or-later
//! Characters as the C library sees them.

/// What `isspace()` of C says without a locale.
pub(crate) fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t'..=b'\r')
}
