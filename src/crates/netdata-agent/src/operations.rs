// SPDX-License-Identifier: GPL-3.0-or-later
//! Long work that the Agent waits for when it ends.
use crate::sys::operations as sys;
use std::{ptr::NonNull, sync::atomic::AtomicBool};

/// Work that goes on. The Agent sets its flag when it ends, and waits until this value is dropped.
///
/// Invariant: it owns an operation.
pub struct Operation(NonNull<sys::PROMQL_OPERATION>);

impl Operation {
    /// `None` when the Agent ends already.
    pub fn begin() -> Option<Self> {
        // SAFETY: it has no conditions, and gives an operation to its caller, or null.
        NonNull::new(unsafe { sys::nd_agent_operation_begin() }).map(Self)
    }

    /// Whether the work has to end. Once it is true it stays so.
    pub fn stop(&self) -> &AtomicBool {
        // SAFETY: the flag is there as long as this value, and all sides use it atomically.
        unsafe { AtomicBool::from_ptr(sys::nd_agent_operation_stop(self.0.as_ptr())) }
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        // SAFETY: this value owns the operation and ends it once.
        unsafe { sys::nd_agent_operation_end(self.0.as_ptr()) }
    }
}
