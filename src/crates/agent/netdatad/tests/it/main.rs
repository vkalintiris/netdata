// SPDX-License-Identifier: GPL-3.0-or-later
//! The program `netdata` from outside. Most tests start a daemon in directories of their own, see [`agent::Agent`].

mod agent;
#[cfg(unix)]
mod difference;

// what it does with its data
#[cfg(unix)]
mod alerts;
#[cfg(unix)]
mod collection;
#[cfg(unix)]
mod exporting;
#[cfg(unix)]
mod nodes;
#[cfg(unix)]
mod storage;
#[cfg(unix)]
mod streaming;

// who talks to it
#[cfg(unix)]
mod cloud;
#[cfg(unix)]
mod commands;
#[cfg(unix)]
mod mcp;
#[cfg(unix)]
mod web;

// its settings
#[cfg(unix)]
mod command_line;
#[cfg(unix)]
mod netdata_conf;
// the stored files are those of Linux, whose plugins and collectors differ
#[cfg(target_os = "linux")]
mod netdata_conf_of_c;

// the process: start, stop, and what is around it
#[cfg(unix)]
mod background;
#[cfg(unix)]
mod environment;
#[cfg(unix)]
mod last_run;
#[cfg(target_os = "linux")]
mod logind;
#[cfg(unix)]
mod signals;
#[cfg(unix)]
mod start;
#[cfg(unix)]
mod stop;
#[cfg(windows)]
mod windows;
