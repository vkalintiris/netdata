// SPDX-License-Identifier: GPL-3.0-or-later
//! The part of the crate for Unix; `windows.rs` has the same names.

use std::borrow::Cow;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt as _;

/// The script as it goes into the line of the shell.
pub(crate) fn script(exec: &[u8]) -> Cow<'_, [u8]> {
    exec.into()
}

/// The line as the shell gets it.
pub(crate) fn line(line: &[u8]) -> OsString {
    OsString::from_vec(line.to_vec())
}
