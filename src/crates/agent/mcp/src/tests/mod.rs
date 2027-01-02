// SPDX-License-Identifier: GPL-3.0-or-later
//! The server against recordings of C (`tests/fixtures/`): the same requests, over the same nodes, samples and functions,
//! and answers that mean the same. `world.rs` is the daemon that the recordings were made with.

mod arguments;
mod functions;
mod known_differences;
mod recorded;
mod server;
mod tools;
mod transports;
mod world;

pub(crate) use world::{World, tool_call};
