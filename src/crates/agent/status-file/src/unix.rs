// SPDX-License-Identifier: GPL-3.0-or-later
//! The part of the crate for Unix; `windows.rs` has the same names. The handlers of signals are the daemon's.

mod files;
mod signal;
mod trace;

pub(crate) use files::{CrashFile, NewCrashFile, open_copy, pause};
pub use signal::SignalCode;
pub(crate) use trace::{modules, walk};
