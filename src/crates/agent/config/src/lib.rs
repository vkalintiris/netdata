// SPDX-License-Identifier: GPL-3.0-or-later
//! Configuration files of the daemon: the ini engine, netdata.conf and its generated form.
//!
//! [`Config`] is one ini file in memory: netdata.conf, cloud.conf, stream.conf or exporting.conf. It remembers every
//! option the daemon asked for, with its default, and [`Config::generate`] writes them out. All subsystems read
//! netdata.conf through one shared `Config`, so that the generated file is complete.
//!
//! The first read of an option decides the default that the generated file shows. Options that the file does not have
//! appear there in the order of their first reads. So read an option at one place, at each start, also when its
//! feature is off.
//!
//! [`sections`] turns what is needed before the logger runs into typed values. What they need to know about the machine
//! comes in [`Facts`]. What they want changed in the process (environment, logs) is returned, for the binary to apply.
//! An engine reads its own section with [`Config`]; the daemon reads the rest in `netdatad/src/settings`, which says who
//! reads what.
//!
//! Files are UTF-8, with LF or CRLF. On Windows the paths of a file, also those written as the Netdata of MSYS took
//! them, are translated where they are read (`paths`), so that all who ask, and the generated file, see paths of Windows.

#![forbid(unsafe_code)]

mod compat;
mod facts;
pub mod host;
mod ini;
mod netdata_conf;
mod paths;
pub mod sections;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as system;
#[cfg(windows)]
use windows as system;

pub use facts::{BuildPaths, Facts, HostFs};
pub use ini::{Config, OnDemand};
pub use nd_sys::Memory;
pub use netdata_conf::{NetdataConf, Startup, path_of_argument};
