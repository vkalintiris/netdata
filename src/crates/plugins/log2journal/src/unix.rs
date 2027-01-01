// SPDX-License-Identifier: GPL-3.0-or-later
//! What only Unix does; `windows.rs` has the same names.

use std::path::PathBuf;

pub use crate::sigpipe::die_on_closed_output;

/// A path as the system takes it.
pub fn file_path(path: &str) -> PathBuf {
    PathBuf::from(path)
}
