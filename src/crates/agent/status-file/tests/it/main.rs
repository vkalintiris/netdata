// SPDX-License-Identifier: GPL-3.0-or-later
//! The status file through the public interface. Every location is a temporary directory.

// what C wrote and answered
mod against_c;
mod crash_record;
#[cfg(windows)]
mod crashes_on_windows;
mod reports;
mod runs;

mod support;
