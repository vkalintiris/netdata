// SPDX-License-Identifier: GPL-3.0-or-later
//! The part of the crate for Unix; `windows.rs` has the same names. The handlers of signals are the daemon's.

#[cfg(not(target_os = "macos"))]
mod elf;
mod files;
#[cfg(target_os = "macos")]
mod macho;
mod signal;
mod trace;

#[cfg(not(target_os = "macos"))]
pub(crate) use elf::modules;
pub(crate) use files::{CrashFile, NewCrashFile, open_copy, pause};
#[cfg(target_os = "macos")]
pub(crate) use macho::modules;
pub use signal::SignalCode;
pub(crate) use trace::walk;
