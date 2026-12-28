// SPDX-License-Identifier: GPL-3.0-or-later
//! What the API says about alerts, as JSON.
//!
//! Dashboards and scripts of users read it: each name, the order of the members and the form of each number stay as they are.

pub mod charts;
pub mod definition;
pub mod history;
pub mod list;
pub mod v1;

pub use crate::json::{Place, Sink};

/// How the answers of the versions 2 and 3 are written.
#[derive(Clone, Copy, Default)]
pub struct Form {
    /// For an assistant, which gets less: only what it can use.
    pub is_mcp: bool,
    /// Times are written as RFC 3339 says, not as numbers.
    pub is_rfc3339: bool,
    pub has_long_names: bool,
    /// The history has the rules of its transitions.
    pub has_definitions: bool,
    /// Also what is missing or not used.
    pub is_debug: bool,
}
