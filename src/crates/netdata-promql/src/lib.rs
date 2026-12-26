// SPDX-License-Identifier: GPL-3.0-or-later
//! PromQL for the Netdata Agent: the C entry, the Prometheus HTTP API, and the Agent's data as the storage of the
//! engine, which is the crate `netdata-promql-engine`.
//!
//! Another crate of the Agent evaluates queries with the engine, on [`Data`], with the options that [`Settings`] gives.

// The Agent calls one function (`interface`), and other crates use two types. So the modules are private, and the compiler
// reports code that nothing reaches. A development build fails on such code; a release build only warns, so a newer compiler that finds more cannot
// break a packaged build.
#![cfg_attr(
    all(debug_assertions, not(any(test, feature = "fixtures"))),
    deny(
        dead_code,
        unused_imports,
        unused_macros,
        unfulfilled_lint_expectations
    )
)]

mod agent;
#[cfg(feature = "agent-tests")]
mod agent_tests;
mod entry;
#[cfg(feature = "fixtures")]
pub mod fixtures;
mod http;
mod interface;
#[cfg(test)]
mod tests;

pub use agent::Data;
pub use interface::Settings;
