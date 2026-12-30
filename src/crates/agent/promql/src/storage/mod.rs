// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-agent/src/storage and netdata-agent/src/sys/storage.rs at 5e09cda807.
//! The stored samples of a metric.
//!
//! The line between the storage engine and this module is the page. The engine has the files, the pages with their
//! decoders, the choice of the tiers and the sum of a counter. This module has the way along the series: from one tier
//! to the next, over holes, and back again.
mod cursor;
mod pages;
mod raw;
mod series;
#[cfg(test)]
mod tests;

pub use cursor::{Cursor, CursorError, CursorOptions, CursorUsage, Next, Sample};
pub use pages::*;
pub use series::{ReadGroup, Resolution, Series, SeriesRequest};
