// SPDX-License-Identifier: GPL-3.0-or-later
//! The tests that need the in-memory agent, and what they share.

use crate::settings::Settings;

mod api;
mod cursor;
mod data;
mod describe;
mod endpoints;
pub(crate) mod memory;
mod query;
pub(crate) mod random;
mod request;
mod selection;

/// The settings of the daemon by default.
pub(crate) const SETTINGS: Settings = Settings {
    lookback_ms: 300_000,
    subquery_step_ms: 60_000,
    experimental_functions: false,
    binary_fill_modifiers: false,
    extended_range_selectors: false,
    start_timestamps: false,
    delayed_name_removal: false,
    pin_window_pages: false,
};
