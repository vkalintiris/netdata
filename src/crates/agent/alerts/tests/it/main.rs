// SPDX-License-Identifier: GPL-3.0-or-later
//! [`nd_alerts::Alerts`] through its public interface, with a fake daemon ([`sim`]) and a clock that the test moves.

mod api;
mod cloud;
mod config;
mod database;
// Windows counts the processor time in steps that are too long
#[cfg(unix)]
mod growth;
mod panics;
mod random;
mod restart;
mod rules;
mod scripts;
mod sim;
mod slow;
