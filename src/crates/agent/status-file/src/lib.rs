// SPDX-License-Identifier: GPL-3.0-or-later
//! The status file: how the last run of the daemon ended, and reports of crashes.
//!
//! [`Session`] owns the status of this run. It loads the previous one, saves the current one at every change,
//! classifies the last exit and prepares the report to post. [`CrashWriter`] saves the status from a signal
//! handler. Everything about the machine and the daemon comes in from the caller as plain values.
//!
//! # Use
//!
//! 1. [`Session::start`]. Share the session behind a mutex.
//! 2. Take [`Session::crash_writer`] and install the signal handlers as [`CrashWriter`] says.
//! 3. [`Session::check_last_exit`], then [`Session::report`]. Send the report without the mutex, then call
//!    [`Session::posted`].
//!
//! The status file has the members of the C daemon, so that either daemon reads what the other wrote.

mod classify;
mod crash;
pub mod exit;
mod hardware;
mod product;
mod report;
mod session;
mod status;
mod store;
pub mod trace;

pub use classify::{Exit, Priority};
pub use crash::{Crash, CrashRecord, CrashWriter, Recorded, SignalCode};
pub use exit::{ExitReason, ExitTracker};
pub use hardware::{Dmi, HardwarePaths};
pub use report::{POST_TIMEOUT, POST_URL, Report, ReportMode, default_reports_enabled};
pub use session::{Fatal, Identity, LastExit, Runtime, Session, SystemInfo};
pub use status::{
    Agent, Boot, CloudStatus, DaemonStatus, DiskSpace, Fault, Footprint, Host, HostId, Id, Known,
    Memory, Metrics, NodeCounts, Pair, Product, Profile, Shutdown, Status, Timings,
};
pub use store::{Locations, PROGRESS_FILENAME, STATUS_FILENAME};
