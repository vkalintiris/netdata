// SPDX-License-Identifier: GPL-3.0-or-later
//! The limits of the process.

use std::io;

/// With how many open files and sockets the process may plan: what holds now, and to what it may be raised.
///
/// Windows has no such limit but the 16 million handles of its table. Those who ask size their own limits by the answer, the
/// web server its sockets, so it is a number as on a large server with another system.
pub fn open_files_limits() -> io::Result<(u64, u64)> {
    const FILES: u64 = 65536;
    Ok((FILES, FILES))
}
