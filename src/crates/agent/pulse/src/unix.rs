// SPDX-License-Identifier: GPL-3.0-or-later
//! The part of the crate for Unix; `windows.rs` has the same names.

/// How many files the process may open.
pub(crate) fn files_limit() -> Option<u64> {
    nd_sys::open_files_limits().ok().map(|(soft, _)| soft)
}
