// SPDX-License-Identifier: GPL-3.0-or-later
//! Enumerations whose numbers and names are part of protocols, configuration and databases.

/// How collected values become stored values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum Algorithm {
    #[default]
    Absolute = 0,
    Incremental = 1,
    PercentOfIncrementalRow = 2,
    PercentOfAbsoluteRow = 3,
}

impl Algorithm {
    /// Unknown names mean absolute.
    pub fn from_name(name: &str) -> Self {
        match name {
            "incremental" => Self::Incremental,
            "percentage-of-incremental-row" => Self::PercentOfIncrementalRow,
            "percentage-of-absolute-row" => Self::PercentOfAbsoluteRow,
            _ => Self::Absolute,
        }
    }
    pub const fn name(self) -> &'static str {
        match self {
            Self::Absolute => "absolute",
            Self::Incremental => "incremental",
            Self::PercentOfIncrementalRow => "percentage-of-incremental-row",
            Self::PercentOfAbsoluteRow => "percentage-of-absolute-row",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum ChartType {
    #[default]
    Line = 0,
    Area = 1,
    Stacked = 2,
    Heatmap = 3,
}

impl ChartType {
    /// Unknown names mean line.
    pub fn from_name(name: &str) -> Self {
        match name {
            "area" => Self::Area,
            "stacked" => Self::Stacked,
            "heatmap" => Self::Heatmap,
            _ => Self::Line,
        }
    }
    pub const fn name(self) -> &'static str {
        match self {
            Self::Line => "line",
            Self::Area => "area",
            Self::Stacked => "stacked",
            Self::Heatmap => "heatmap",
        }
    }
}

/// Where the samples of a tier are kept. The numbers are stored in the metadata database.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum DbMode {
    None = 0,
    Ram = 1,
    Alloc = 4,
    DbEngine = 5,
}

impl DbMode {
    /// Unknown names mean ram.
    pub fn from_name(name: &str) -> Self {
        match name {
            "none" => Self::None,
            "alloc" => Self::Alloc,
            "dbengine" => Self::DbEngine,
            _ => Self::Ram,
        }
    }
    pub const fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Ram => "ram",
            Self::Alloc => "alloc",
            Self::DbEngine => "dbengine",
        }
    }
}
