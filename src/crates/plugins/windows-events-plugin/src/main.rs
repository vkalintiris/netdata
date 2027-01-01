// SPDX-License-Identifier: GPL-3.0-or-later
//! `windows-events.plugin`: the Function `windows-events`, which shows the event log of Windows as a table of logs.
//!
//! The event log has channels (`System`, `Netdata/Daemon`). Each event has a few values of the system, all numbers or short
//! texts, and data of its own. The names of its numbers, and its message, are in files of the program that wrote it, its
//! publisher.
//!
//! The way of the data, for each call:
//!
//! ```text
//! channels ──▶ which ones to read ─┐
//!                                  ▼
//! event log ──▶ event ──▶ row ──▶ logs-query ──▶ page, facets, histogram ──▶ answer
//!                          ▲                          │                        ▲
//! publishers, accounts ────┘ names                    └─▶ message, XML ────────┘
//! ```
//!
//! - [`event_log`] says what is asked of Windows, as traits. [`windows`] asks; the tests have an event log of their own.
//! - [`channels`] knows the channels. They are scanned in the background, and no call waits for that when it is known well
//!   enough what there is.
//! - [`publishers`] and [`accounts`] remember names.
//! - [`columns`] has the columns of the table, [`row`] fills them, [`xml`] makes the message. That is done only for the
//!   rows of the page, or for all rows when the user searches.
//! - [`query`] reads the channels for `logs-query`, and [`function`] is the Function.
//!
//! With the argument `debug` it prints the answer of one call, and ends.

#![cfg_attr(not(windows), forbid(unsafe_code))]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)
)]

mod accounts;
mod channels;
mod columns;
mod event_log;
#[cfg(test)]
mod fake;
mod function;
mod publishers;
mod query;
mod row;
#[cfg(not(windows))]
mod unix;
#[cfg(windows)]
mod windows;
mod xml;

use std::sync::Arc;

use function::WindowsEvents;
use nd_plugin::*;
#[cfg(not(windows))]
use unix as system;
#[cfg(windows)]
use windows as system;

const ABOUT: About = About {
    name: "windows-events.plugin",
    summary: "The event log of Windows, as a table of logs",
    options: "  debug                   print the answer of one call, and end\n",
    ..About::DEFAULT
};

fn main() {
    run(&ABOUT, |mut plugin| {
        let mut is_sample = false;
        plugin.arguments(|argument, _| {
            is_sample |= argument == "debug";
            Ok(false)
        })?;
        let event_log = system::open().map_err(End::disable)?;
        let function = Arc::new(WindowsEvents::new(event_log));
        if is_sample {
            return Err(End::Answer(function.sample()));
        }
        plugin.collect_and_answer(&[] as &[ModuleDef], (), |_| function.functions())
    })
}
