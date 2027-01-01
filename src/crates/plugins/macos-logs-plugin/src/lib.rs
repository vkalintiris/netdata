// SPDX-License-Identifier: GPL-3.0-or-later
//! The Function `macos-logs`, which shows the unified log of macOS as a table of logs. The program around it is `main.rs`.
//!
//! The way of the data, for each call:
//!
//! ```text
//! request ──▶ window, filters ──▶ steps, predicate ─┐
//!                                                   ▼
//! unified log ──▶ entry ──▶ row ──▶ logs-query ──▶ page, facets, histogram ──▶ answer
//!                                                   │                            ▲
//!                                                   └─▶ message ─────────────────┘
//! ```
//!
//! - [`log_store`] says what is asked of the system, as traits, and how a store behaves. [`macos`] asks; the tests have a
//!   store of their own.
//! - [`columns`] has the columns of the table, [`row`] fills them. The texts of an entry are made only for the rows of the
//!   page, or for all rows when the user searches.
//! - [`predicate`] has the filters that the store applies itself, which is many times faster.
//! - [`query`] reads the log for `logs-query`, in the pieces that [`steps`] cuts.
//! - [`ending`] ends the program when the system has no more threads for it.
//! - [`function`] is the Function, and [`known`] the values that it lists from earlier calls.

#![cfg_attr(not(target_os = "macos"), forbid(unsafe_code))]
#![deny(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)
)]

mod columns;
mod ending;
#[cfg(test)]
mod fake;
mod function;
mod known;
pub mod log_store;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(target_os = "macos"))]
mod other;
mod predicate;
mod query;
mod row;
mod steps;

#[cfg(target_os = "macos")]
pub use macos::SystemLog;
#[cfg(not(target_os = "macos"))]
pub use other::SystemLog;

pub use function::{HELP, MacosLogs, NAME, Response, TIMEOUT_SECONDS, WORKERS};
