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
//! [`sections`] turns the sections that the daemon core owns into typed values. What they need to know about the
//! machine comes in [`Facts`]. What they want changed in the process (environment, allocator, logs) is returned, for
//! the binary to apply.

mod compat;
mod facts;
mod ini;
#[cfg(target_os = "linux")]
pub mod linux;
mod netdata_conf;
pub mod paths;
pub mod sections;

pub use facts::{BuildPaths, Facts, HostFs, Memory};
pub use ini::{Config, OnDemand, parse_boolean};
pub use netdata_conf::{NetdataConf, Startup};
