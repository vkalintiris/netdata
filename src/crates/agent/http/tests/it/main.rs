// SPDX-License-Identifier: GPL-3.0-or-later
//! A running server over real sockets, and the parser of requests over bytes in memory.

mod client;
mod cloud;
mod files;
mod limits;
mod listeners;
mod parsing;
mod responses;
mod site;
mod timeouts;
mod upgrades;
