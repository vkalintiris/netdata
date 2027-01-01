// SPDX-License-Identifier: GPL-3.0-or-later
//! The part of the crate for Windows; `unix.rs` has the same names.

/// The processor time of the process, of its own code and of the kernel for it, in microseconds.
pub(crate) fn process_time() -> Option<(u64, u64)> {
    nd_sys::windows::processor_time()
}

/// How many files the process may open. Windows has no such limit, and what is shown as `open` are all its handles.
pub(crate) fn files_limit() -> Option<u64> {
    None
}
