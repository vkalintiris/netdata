// SPDX-License-Identifier: GPL-3.0-or-later
//! Messages to standard error.

use std::fmt::Display;
use std::io::Write;

/// Writes one line, and goes on when it cannot be written: a full disk or a closed log must not stop the entries,
/// as the panic of `eprintln!` would.
pub fn report(message: impl Display) {
    let _ = writeln!(std::io::stderr(), "{message}");
}
