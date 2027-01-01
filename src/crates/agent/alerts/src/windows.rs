// SPDX-License-Identifier: GPL-3.0-or-later
//! The part of the crate for Windows; `unix.rs` has the same names.

use std::borrow::Cow;
use std::ffi::OsString;

use netdata_health_engine::exec;

/// The script as it goes into the line. It comes from `netdata.conf`, whose reader has translated paths of MSYS.
pub(crate) fn script(script: &[u8]) -> Cow<'_, [u8]> {
    exec::script_for_windows(script, str::to_owned).into()
}

/// The line as `nd-process` gets it.
pub(crate) fn line(line: Vec<u8>) -> OsString {
    exec::line_for_windows(&line).into()
}
