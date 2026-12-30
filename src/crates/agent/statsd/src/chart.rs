// SPDX-License-Identifier: GPL-3.0-or-later
//! What a flush returns: the charts, as the collector defines them, and their values.

use std::sync::Arc;

use nd_base::{Algorithm, ChartType};
use nd_text::sanitize::{RRD_STRING, fix_chart_name, text_sanitize};

pub const PLUGIN: &str = "statsd.plugin";

/// Of private charts, and of application charts that give none.
pub const PRIORITY_PRIVATE: i64 = 90000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DimensionDef {
    pub id: String,
    pub name: String,
    pub algorithm: Algorithm,
    pub multiplier: i32,
    /// Never zero.
    pub divisor: i32,
    pub hidden: bool,
    pub ignore_resets: bool,
}

impl DimensionDef {
    /// Without a name the id is the name; a given name is sanitized.
    pub(crate) fn new(
        id: &str,
        name: &[u8],
        algorithm: Algorithm,
        multiplier: i32,
        divisor: i32,
    ) -> Self {
        Self {
            id: id.to_string(),
            name: if name.is_empty() {
                id.to_string()
            } else {
                rrd_text(name)
            },
            algorithm,
            multiplier,
            divisor: if divisor == 0 { 1 } else { divisor },
            hidden: false,
            ignore_resets: false,
        }
    }
}

/// A chart. Ids and texts are already in the form the daemon shows them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChartDef {
    /// The part of the id before the dot.
    pub type_id: String,
    /// `type.id`.
    pub id: String,
    /// `type.name`.
    pub name: String,
    pub family: String,
    pub context: String,
    pub title: String,
    pub units: String,
    pub module: String,
    pub priority: i64,
    pub update_every: u32,
    pub chart_type: ChartType,
    pub hidden: bool,
    /// The first sample is stored, not only used to start the rates.
    pub store_first: bool,
    /// The `history` of an application file; `None` is the default of the host.
    pub history: Option<u32>,
    /// In the order of creation. A later definition only adds to it.
    pub dimensions: Vec<DimensionDef>,
}

impl ChartDef {
    pub const fn plugin(&self) -> &'static str {
        PLUGIN
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChartUpdate {
    /// The same allocation as in the flush before, when nothing about the chart changed.
    pub chart: Arc<ChartDef>,
    /// One for each dimension. `None` leaves a gap.
    pub values: Vec<Option<i64>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Flush {
    /// The charts collected now, each id once.
    pub charts: Vec<ChartUpdate>,
    /// Ids of charts to mark obsolete, after their values above.
    pub obsolete: Vec<String>,
}

pub(crate) fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Sanitizes a title, family, context, units or dimension name.
pub(crate) fn rrd_text(text: &[u8]) -> String {
    lossy(&text_sanitize(text, text.len() * 2 + 1, &RRD_STRING, true, "").text)
}

/// An id or name of a chart, with the characters that it may not have replaced.
pub(crate) fn chart_id(text: &[u8]) -> String {
    lossy(&fix_chart_name(text))
}
