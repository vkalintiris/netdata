// SPDX-License-Identifier: GPL-3.0-or-later
//! Dynamic configuration as a plugin, health and a user see it, through the public interface.
//!
//! Lines, statuses and file contents expected here were taken from the C daemon: the same test plugin was run
//! under both, with the same requests to `/api/v1/config`.

mod callbacks;
mod commands;
mod daemon;
mod restore;
mod saved;
mod support;
