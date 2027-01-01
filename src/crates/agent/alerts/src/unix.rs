// SPDX-License-Identifier: GPL-3.0-or-later
//! The part of the crate for Unix; `windows.rs` has the same names.

use std::path::PathBuf;

/// The path of a rule file as users and scripts get it.
pub(crate) fn in_one_form(path: PathBuf) -> PathBuf {
    path
}
