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
mod environment;
mod files;
mod malloc;
mod process;
mod sched;
mod semaphore;

pub use clock::{ClockState, clock_state};
pub use environment::{clear_environment, has_rights_of_its_file};
pub use files::{close_from, close_range, close_range_on_exec, duplicate_above, set_close_on_exec};
pub use malloc::{Allocator, allocator, trim_malloc, tune_malloc};
pub use process::{at_exit, exit_now, wait_raw};
pub use sched::{nice_level, priorities, scheduler, set_nice_level, set_scheduler};
pub use semaphore::{NamedSemaphore, semaphore_limits, semaphores_used};
