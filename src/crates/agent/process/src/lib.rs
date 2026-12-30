// SPDX-License-Identifier: GPL-3.0-or-later
//! Child processes: plugins, scripts and helpers of the daemon.
//!
//! - [`Spawner`] starts a [`Command`] as a [`Child`] in its own process group, with no signal mask, ignored signal
//!   or file descriptor of the daemon. A child is stopped with [`Child::stop`].
//! - [`Spawner::run`] and [`Pool`] run a command once and collect its output within [`Limits`].
//! - [`PluginEnv`] is the environment of plugins and scripts.
//! - [`plugins::Supervisor`] finds the plugins in their directories and keeps them running.
//!
//! # What the daemon must do
//!
//! - Create the [`Spawner`] after it has daemonized and dropped privileges: children get the credentials,
//!   priorities, umask and working directory of the daemon.
//! - Not ignore or block `SIGCHLD`, and ignore `SIGPIPE` (the default of Rust programs).
//! - Not wait for children it did not start itself (`waitpid(-1)`).
//!
//! # No orphans
//!
//! Every process group of a child is also known to a small shell, the keeper, which reads them from a pipe. When
//! the daemon dies in any way, the pipe closes and the keeper ends the groups that are left.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)
)]

mod child;
mod env;
mod keeper;
pub mod plugins;
mod run;
mod spawn;
mod stderr;
mod stdin;
mod sys;

pub use child::{Child, Ended, Grace, Sent, Spawner};
pub use env::{Directories, PluginEnv, Registry, default_path};
pub use run::{Limits, Output, Pool, RunError};
pub use spawn::{Command, Stderr, Stdout};
pub use stderr::{StderrKind, StderrLimits, StderrLine, StderrLog, TracingLog};
pub use stdin::Stdin;

/// The signals of `Child::signal`.
pub use nix::sys::signal::Signal;

/// Unit tests that start processes take turns: a child that has not reached `exec` holds every pipe of the others,
/// which hides the death of a keeper from its writer.
#[cfg(test)]
static SPAWNING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
