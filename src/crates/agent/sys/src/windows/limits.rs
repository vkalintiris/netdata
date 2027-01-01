// SPDX-License-Identifier: GPL-3.0-or-later
//! The limits of the process.

use std::io;

/// How many handles the process may have: what holds now, and to what it may be raised. It is the size of the table of the
/// kernel, and no setting.
pub fn open_files_limits() -> io::Result<(u64, u64)> {
    const HANDLES: u64 = 1 << 24;
    Ok((HANDLES, HANDLES))
}
