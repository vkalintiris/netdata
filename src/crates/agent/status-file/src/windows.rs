// SPDX-License-Identifier: GPL-3.0-or-later
//! The part of the crate for Windows; `unix.rs` has the same names. Public here is what only Windows has: the handler of
//! crashes.

mod crash;
mod files;
mod trace;

pub use crash::{abort, ends_in_abort, watch_crashes};
pub(crate) use files::{CrashFile, NewCrashFile, open_copy, pause};
pub(crate) use trace::{modules, walk};

pub use crate::exception::SignalCode;
