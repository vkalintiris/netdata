// SPDX-License-Identifier: GPL-3.0-or-later
//! The part of the crate for Windows; `unix.rs` has the same names.

use std::ffi::OsString;
use std::path::PathBuf;

use netdata_health_engine::exec;

/// The line as `nd-process` gets it.
pub(crate) fn line(line: Vec<u8>) -> OsString {
    exec::line(&line).into()
}

/// The path of a rule file as users and scripts get it: with slashes, as the alerts of `health.d` have it. One that is no
/// valid Unicode stays as it is.
pub(crate) fn in_one_form(path: PathBuf) -> PathBuf {
    match path.to_str() {
        Some(text) => exec::with_slashes(text).into(),
        None => path,
    }
}
