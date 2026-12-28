// SPDX-License-Identifier: GPL-3.0-or-later
//! The alert rules of `alerts.d` in the Netdata Agent: it gives the engine, the crate `netdata-alert-rules`, its files, its
//! data and the time, and the Agent what changed.

// The Agent calls the functions of `interface`, so the modules are private and the compiler reports code that they do not
// reach. A development build fails on such code; a release build only warns, so a newer compiler that finds more cannot
// break a packaged build.
#![cfg_attr(
    all(debug_assertions, not(test)),
    deny(
        dead_code,
        unused_imports,
        unused_macros,
        unfulfilled_lint_expectations
    )
)]
#![deny(
    clippy::missing_safety_doc,
    clippy::undocumented_unsafe_blocks,
    improper_ctypes,
    unsafe_op_in_unsafe_fn
)]
// The tests have neither of the two that need the Agent, and so not all users of the rest.
#![cfg_attr(test, allow(dead_code))]

#[cfg(not(test))]
mod cloud;
mod config;
#[cfg(not(test))]
mod db;
mod definition;
#[cfg(not(test))]
mod entry;
mod files;
mod form;
#[cfg(not(test))]
mod interface;
#[cfg(not(test))]
mod log;
mod mail;
mod nodes;
mod place;
#[cfg(not(test))]
mod post;
mod prometheus;
mod published;
#[cfg(not(test))]
mod readers;
mod schedule;
#[cfg(not(test))]
mod store;
#[cfg(all(feature = "agent-tests", not(test)))]
mod trace;
mod transition;
mod trial;
