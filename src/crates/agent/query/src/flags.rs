// SPDX-License-Identifier: GPL-3.0-or-later
//! The bit sets of a query. Their numbers are those of C: clients and Cloud read them.

use bitflags::bitflags;

bitflags! {
    /// The `options` of a request. C: `RRDR_OPTIONS` and `rrdr_options.c`. The engine reads the ones named here; the
    /// writers own the others, which pass through unchanged (use [`Options::from_bits_retain`]).
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Options: u64 {
        const NONZERO = 1 << 0;
        const ABSOLUTE = 1 << 2;
        /// The four that pick how one value is made of the dimensions of a row; see [`crate::reduce`].
        const DIMS_MIN2MAX = 1 << 3;
        const DIMS_AVERAGE = 1 << 4;
        const DIMS_MIN = 1 << 5;
        const DIMS_MAX = 1 << 6;
        const NULL2ZERO = 1 << 9;
        const PERCENTAGE = 1 << 14;
        const UNALIGNED = 1 << 15;
        const NATURAL_POINTS = 1 << 19;
        const VIRTUAL_POINTS = 1 << 20;
        const ANOMALY_BIT = 1 << 21;
        /// Not aggregated to the end, for Cloud to merge.
        const RAW = 1 << 22;
        const GROUP_BY_LABELS = 1 << 29;
    }
}

bitflags! {
    /// What a cell of the result says about itself. An agreed bit map with Cloud.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct ValueFlags: u8 {
        const EMPTY = 1;
        const RESET = 2;
        const PARTIAL = 4;
    }
}

bitflags! {
    /// What a metric, or a column of the result, is.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct DimFlags: u8 {
        const HIDDEN = 1;
        const NONZERO = 2;
        const SELECTED = 4;
        const QUERIED = 8;
        const FAILED = 16;
        const GROUPED = 32;
        /// Some metric behind it is not a per-second rate. Negative, so that it survives merging.
        const NOT_RATE = 64;
    }
}

bitflags! {
    /// The keys of one group-by pass.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct GroupBy: u16 {
        const SELECTED = 1;
        const DIMENSION = 2;
        const INSTANCE = 4;
        const LABEL = 8;
        const NODE = 16;
        const CONTEXT = 32;
        const UNITS = 64;
        const PERCENTAGE_OF_INSTANCE = 128;
    }
}

impl GroupBy {
    /// The names, in the order the answers echo them.
    pub const NAMES: [(&'static str, GroupBy); 8] = [
        ("dimension", Self::DIMENSION),
        ("instance", Self::INSTANCE),
        ("percentage-of-instance", Self::PERCENTAGE_OF_INSTANCE),
        ("label", Self::LABEL),
        ("node", Self::NODE),
        ("context", Self::CONTEXT),
        ("units", Self::UNITS),
        ("selected", Self::SELECTED),
    ];

    /// Names separated by comma, bar or space; unknown ones are ignored. `percentage-of-instance` and then `selected`
    /// each stand alone.
    pub fn parse(text: &str) -> Self {
        let mut by = Self::empty();
        for word in text.split([',', '|', ' ']) {
            if let Some((_, flag)) = Self::NAMES.iter().find(|(name, _)| *name == word) {
                by |= *flag;
            }
        }
        if by.contains(Self::PERCENTAGE_OF_INSTANCE) {
            Self::PERCENTAGE_OF_INSTANCE
        } else if by.contains(Self::SELECTED) {
            Self::SELECTED
        } else {
            by
        }
    }

    pub fn names(self) -> impl Iterator<Item = &'static str> {
        Self::NAMES
            .iter()
            .filter(move |(_, flag)| self.contains(*flag))
            .map(|(name, _)| *name)
    }
}

/// How the metrics of a group become one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Aggregation {
    #[default]
    Average,
    Min,
    Max,
    Sum,
    Percentage,
    /// The value farthest from zero.
    Extremes,
}

impl Aggregation {
    /// Unknown names mean average.
    pub fn parse(name: &str) -> Self {
        match name {
            "min" => Self::Min,
            "max" => Self::Max,
            "sum" => Self::Sum,
            "percentage" => Self::Percentage,
            "extremes" => Self::Extremes,
            _ => Self::Average,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Average => "average",
            Self::Min => "min",
            Self::Max => "max",
            Self::Sum => "sum",
            Self::Percentage => "percentage",
            Self::Extremes => "extremes",
        }
    }
}
