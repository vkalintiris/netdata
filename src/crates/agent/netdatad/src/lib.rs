// SPDX-License-Identifier: GPL-3.0-or-later
//! The Netdata daemon: it starts, joins and stops the parts of the agent.
//!
//! A program calls [`start::main`] as its first action, while the process has one thread: it forks, changes the user and
//! sets variables of the environment. It returns when the daemon has ended. The rest is public for the tests of this crate.
//!
//! - [`start`] is what happens before there is more than one thread: the command line, the configuration, the
//!   directories, the status file, the sockets, the change of user.
//! - [`daemon`] comes next: it calls `open` and `start` of [`boot`], waits for signals and commands, and stops the parts.
//! - [`boot`] makes the engines and starts the [`parts`] in order.
//! - [`frame`] and [`shutdown`] are how parts are started, run periodically and stopped.
//! - [`commands`] and [`protocol`] are for `netdatacli`, the second binary.
//!
//! Nothing is global. [`start::Ground`] owns what every part may need, and is given to [`daemon::run`];
//! [`boot::Agent`] has the engines. The exceptions are of the process: the logger and the handlers of deadly signals.

#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)
)]

pub use nd_cli as protocol;

pub mod boot;
pub mod built;
pub mod cmdline;
pub mod commands;
#[cfg(test)]
mod crashes;
pub mod daemon;
pub mod directories;
pub mod environment;
pub mod frame;
mod help;
mod init;
mod logind;
mod memory;
pub mod parts;
pub mod privileges;
pub mod report;
pub mod scripts;
pub mod settings;
pub mod shutdown;
pub mod start;
pub mod status;
mod sys;
mod system;
mod tools;
