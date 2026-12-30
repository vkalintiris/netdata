// SPDX-License-Identifier: GPL-3.0-or-later
//! Dynamic configuration: what can be configured while the daemon runs, and what users changed.
//!
//! Plugins (the `CONFIG` keyword, [`DynCfg::config`]) and the daemon ([`DynCfg::add`]) register configurations.
//! Users change them with the Function `config`, which [`DynCfg`] registers on the local host: `config tree` shows
//! them and `config <id> <command>` goes to the owner. The daemon stores what the owner accepted in
//! `<varlib>/config/*.dyncfg`, and repeats it when the owner registers the configuration again.
//!
//! # Use
//!
//! 1. [`DynCfg::new`] before the plugins start. The varlib directory must exist.
//! 2. Give each `CONFIG` line of a plugin to [`DynCfg::config`]; `false` is a protocol error.
//! 3. The daemon's own configurations: [`DynCfg::add`] with a [`Configurable`], [`DynCfg::status`],
//!    [`DynCfg::remove`].
//! 4. At the stop, [`DynCfg::wait_for_writes`]: files are written in the background.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)
)]

mod add;
mod audit;
mod call;
mod complete;
mod daemon;
mod files;
mod intercept;
mod node;
mod outbox;
mod policy;
mod registration;
mod request;
mod restore;
mod saving;
mod service;
#[cfg(test)]
mod tests;
mod tree;
mod writer;

pub use daemon::{Configurable, Declaration, Request, message};
pub use node::Action;
pub use request::api_command;
pub use service::{DynCfg, Settings};
pub use tree::Agent;

pub use nd_plugin_proto::dyncfg::{Cmds, ConfigType, SourceType, Status};
