// SPDX-License-Identifier: GPL-3.0-or-later
//! The names that parameters take, with all their aliases. An unknown name in a list is ignored, and the first name of
//! a bit is the one the answers echo.
//!
//! Content types are in [`nd_http::ContentType`], time groupings in [`nd_timegroup::TimeGrouping`].

mod contexts;
mod data;
mod format;

pub use contexts::{
    AlertStatuses, ContextOptions, ContextsOptions, context_options, contexts_options,
};
pub use data::{contexts_of_data, options, options_names};
pub use format::Format;
use nd_timegroup::TimeGrouping;

/// The words of a list parameter.
pub(crate) fn words(list: &str) -> impl Iterator<Item = &str> {
    list.split([',', ' ', '|']).filter(|w| !w.is_empty())
}

/// The bits of the known words of a list.
fn bits(table: &[(&str, u8)], list: &str) -> u64 {
    words(list)
        .filter_map(|w| table.iter().find(|(name, _)| *name == w))
        .fold(0, |bits, (_, bit)| bits | 1 << bit)
}

/// An unknown time grouping is the average, as in C.
pub fn time_grouping(name: Option<&str>) -> TimeGrouping {
    name.and_then(TimeGrouping::from_name)
        .unwrap_or(TimeGrouping::Average)
}
