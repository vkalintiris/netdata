// SPDX-License-Identifier: GPL-3.0-or-later
//! What the API says about alerts, as JSON.
//!
//! Dashboards and scripts of users read it: each name, the order of the members and the form of each number stay as they are.

pub mod v1;

pub use crate::json::Sink;
