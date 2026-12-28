// SPDX-License-Identifier: GPL-3.0-or-later
//! Queries that give one value of a chart.
use crate::sys::lookup as sys;
use std::{ffi::c_void, ptr::NonNull};

/// The memory that queries of one thread use one after the other. It grows with the largest one, so keep it for one round of
/// queries.
///
/// Invariant: it owns a `ONEWAYALLOC` of C.
pub struct Scratch(NonNull<c_void>);

impl Scratch {
    /// Without memory of its own yet.
    #[expect(clippy::new_without_default, reason = "it is not a value")]
    pub fn new() -> Self {
        // SAFETY: nothing is asked of the caller, and C never returns null.
        Self(unsafe { NonNull::new_unchecked(sys::onewayalloc_create(0)) })
    }

    /// The memory for C, which may change what is in it.
    pub fn as_ptr(&mut self) -> *mut c_void {
        self.0.as_ptr()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // SAFETY: this value owns the memory and gives it back once.
        unsafe { sys::onewayalloc_destroy(self.0.as_ptr()) }
    }
}
