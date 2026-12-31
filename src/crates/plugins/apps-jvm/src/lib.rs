// SPDX-License-Identifier: GPL-3.0-or-later
//! What running Java virtual machines tell about themselves, and the helper that reads it.
//!
//! A HotSpot JVM keeps its counters in a memory-mapped file, `/tmp/hsperfdata_<user>/<pid>`
//! ("PerfData"). Reading it needs no agent and no port in the JVM. It needs two things that must
//! not meet in one process:
//!
//! - **Privileges**, to find and open a file of another user. apps.plugin has them. This library
//!   runs there and only ever looks at what the kernel says about a process ([`source`]).
//! - **Parsing** of bytes that the watched process writes as it pleases, so a damaged or hostile
//!   file. That happens in `apps-jvm-reader`: a child with the plugin's real user, no
//!   capabilities and a system call filter. It gets one open read-only file at a time and can only
//!   answer with numbers, which are checked again ([`wire`]).
//!
//! The way of the data, once per collection of apps.plugin:
//!
//! 1. apps.plugin gives [`Monitor::collect`] the processes named [`COMMAND`]. It never waits: it
//!    takes the readings finished since the last collection and asks for new ones, so a value
//!    may be one collection old and says when it was read.
//! 2. Worker threads find each JVM's file and hand it to a reader process.
//! 3. Each JVM gets a chart identity that outlives restarts of its service or container where
//!    that can be proven (module `history`).
//! 4. The [`Report`] that comes back holds the charts and their values. [`Table`] answers the
//!    `jvm` Function from the same collection.

mod charts;
mod history;
mod identity;
mod launch;
mod monitor;
#[doc(hidden)]
pub mod perfdata;
mod pool;
mod procfs;
mod program;
mod report;
mod source;
mod table;
#[doc(hidden)]
pub mod wire;

pub use charts::{ChartDef, Dimension, MODULE};
pub use monitor::{Monitor, Options, StartError, enabled_by};
pub use program::ReaderProgram;
pub use report::{Chart, Container, Parent, Process, Report};
pub use table::{
    FUNCTION_HELP, FUNCTION_NAME, FUNCTION_PRIORITY, FunctionReply, Table, function_access,
};

/// The kernel command name of the processes that are monitored.
pub const COMMAND: &str = "java";

/// The file name of the helper program, installed beside apps.plugin.
pub const READER_NAME: &str = "apps-jvm-reader";
