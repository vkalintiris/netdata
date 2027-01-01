// SPDX-License-Identifier: GPL-3.0-or-later
//! Lines for the log of the system.

use std::ffi::{CStr, c_int};

/// Hands a line to the unified log, as the function of C does: `/var/run/syslog` takes datagrams too, but what comes by it
/// is not kept any more. `priority` has the facility in it. The line gets the name and the id of the process, and is cut
/// after about 1000 bytes.
pub fn syslog(priority: c_int, line: &CStr) {
    // SAFETY: the format takes one string, and that is what it gets
    unsafe { libc::syslog(priority, c"%s".as_ptr(), line.as_ptr()) };
}
