// SPDX-License-Identifier: GPL-3.0-or-later
//! A whole plugin, from its start to its end. The tests play the daemon; the plugin is `src/bin/test-plugin.rs`.

/// What the tests have of the daemon.
mod daemon;
/// What ends a plugin, and what the daemon hears then.
mod end;
/// Calls of Functions.
mod functions;
/// The command line, the environment, and the first charts.
mod start;
