// SPDX-License-Identifier: GPL-3.0-or-later
//! What the modules of the Unix systems ask the system.

#[cfg(not(target_os = "macos"))]
pub(crate) use nd_collect_framework::page_size;
#[cfg(not(target_os = "macos"))]
pub(crate) use nd_sys::unix::semaphores_used;
pub(crate) use nd_sys::{ClockState, clock_state};
