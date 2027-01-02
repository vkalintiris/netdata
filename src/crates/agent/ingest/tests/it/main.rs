// SPDX-License-Identifier: GPL-3.0-or-later
//! Lines of plugins and children applied to a daemon's model in memory.

#![allow(clippy::unwrap_used)]

mod charts;
mod daemon;
mod functions;
mod history_after_a_kill;
mod labels;
mod like_c;
mod odd_input;
#[cfg(unix)]
mod plugins;
mod refusals;
mod replication;
mod vnodes;
mod wrong_lines;
