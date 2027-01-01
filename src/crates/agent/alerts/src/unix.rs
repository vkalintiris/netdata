// SPDX-License-Identifier: GPL-3.0-or-later
//! The part of the crate for Unix; `windows.rs` has the same names.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt as _;
use std::path::PathBuf;

/// The line as the shell gets it.
pub(crate) fn line(line: Vec<u8>) -> OsString {
    OsString::from_vec(line)
}

/// The path of a rule file as users and scripts get it.
pub(crate) fn in_one_form(path: PathBuf) -> PathBuf {
    path
}
