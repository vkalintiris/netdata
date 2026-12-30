// SPDX-License-Identifier: GPL-3.0-or-later
//! The system calls that neither the standard library nor `nix` wraps, so that their `unsafe` code is in one place.
//!
//! A call belongs here when a function can make it sound whoever calls it, or can say in a few words what the caller has
//! to promise. What only makes sense where it is used stays there, such as the handlers of signals.

#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)
)]

mod clock;
mod files;
mod process;
mod semaphore;

pub use clock::{ClockState, clock_state};
pub use files::{close_range_on_exec, duplicate_above};
pub use process::{at_exit, exit_now, wait_raw};
pub use semaphore::{NamedSemaphore, semaphore_limits, semaphores_used};
