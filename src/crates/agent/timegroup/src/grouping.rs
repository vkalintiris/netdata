// SPDX-License-Identifier: GPL-3.0-or-later
//! The registry of methods: names, aliases and what each one asks from the query executor.
//! C: `query-group-over-time.c`.

use crate::{Condition, InvalidCondition};

/// What the executor reads from a stored point, above all from the aggregated points of the higher tiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TierFetch {
    /// `sum / count`.
    Average,
    Min,
    Max,
    /// `sum`.
    Sum,
}

/// How the executor projects a stored point on an output row that does not end where the point ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointMode {
    /// Interpolate between neighbouring points.
    Linear,
    /// Keep the value of the point.
    Hold,
    /// Prorate by overlap, so that totals are conserved.
    Total,
}

/// A time grouping method. The number in a variant's name is its built-in percentage, which the query's
/// `time_group_options` override.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TimeGrouping {
    #[default]
    Average,
    Min,
    Max,
    Sum,
    IncrementalSum,
    TrimmedMean1,
    TrimmedMean2,
    TrimmedMean3,
    TrimmedMean5,
    TrimmedMean10,
    TrimmedMean15,
    TrimmedMean20,
    TrimmedMean25,
    Median,
    TrimmedMedian1,
    TrimmedMedian2,
    TrimmedMedian3,
    TrimmedMedian5,
    TrimmedMedian10,
    TrimmedMedian15,
    TrimmedMedian20,
    TrimmedMedian25,
    Percentile25,
    Percentile50,
    Percentile75,
    Percentile80,
    Percentile90,
    Percentile95,
    Percentile97,
    Percentile98,
    Percentile99,
    Stddev,
    /// Coefficient of variation.
    Cv,
    /// Single exponential smoothing.
    Ses,
    /// Double exponential smoothing.
    Des,
    PercentageOfSamples,
    Extremes,
    Latest,
    PercentageOfTime,
    NumberOfFlaps,
    NumberOfTimes,
}

impl TimeGrouping {
    /// Every accepted name, in the order of the C registry. The first name of a method is the one echoed back.
    pub const NAMES: &'static [(&'static str, TimeGrouping)] = &[
        ("average", Self::Average),
        ("avg", Self::Average),
        ("mean", Self::Average),
        ("trimmed-mean1", Self::TrimmedMean1),
        ("trimmed-mean2", Self::TrimmedMean2),
        ("trimmed-mean3", Self::TrimmedMean3),
        ("trimmed-mean5", Self::TrimmedMean5),
        ("trimmed-mean10", Self::TrimmedMean10),
        ("trimmed-mean15", Self::TrimmedMean15),
        ("trimmed-mean20", Self::TrimmedMean20),
        ("trimmed-mean25", Self::TrimmedMean25),
        ("trimmed-mean", Self::TrimmedMean5),
        ("incremental_sum", Self::IncrementalSum),
        ("incremental-sum", Self::IncrementalSum),
        ("median", Self::Median),
        ("trimmed-median1", Self::TrimmedMedian1),
        ("trimmed-median2", Self::TrimmedMedian2),
        ("trimmed-median3", Self::TrimmedMedian3),
        ("trimmed-median5", Self::TrimmedMedian5),
        ("trimmed-median10", Self::TrimmedMedian10),
        ("trimmed-median15", Self::TrimmedMedian15),
        ("trimmed-median20", Self::TrimmedMedian20),
        ("trimmed-median25", Self::TrimmedMedian25),
        ("trimmed-median", Self::TrimmedMedian5),
        ("percentile25", Self::Percentile25),
        ("percentile50", Self::Percentile50),
        ("percentile75", Self::Percentile75),
        ("percentile80", Self::Percentile80),
        ("percentile90", Self::Percentile90),
        ("percentile95", Self::Percentile95),
        ("percentile97", Self::Percentile97),
        ("percentile98", Self::Percentile98),
        ("percentile99", Self::Percentile99),
        ("percentile", Self::Percentile95),
        ("min", Self::Min),
        ("max", Self::Max),
        ("sum", Self::Sum),
        ("stddev", Self::Stddev),
        ("cv", Self::Cv),
        ("rsd", Self::Cv),
        ("coefficient-of-variation", Self::Cv),
        ("ses", Self::Ses),
        ("ema", Self::Ses),
        ("ewma", Self::Ses),
        ("des", Self::Des),
        ("percentage-of-samples", Self::PercentageOfSamples),
        ("countif", Self::PercentageOfSamples),
        ("percentage-of-time", Self::PercentageOfTime),
        ("number-of-flaps", Self::NumberOfFlaps),
        ("number-of-times", Self::NumberOfTimes),
        ("extremes", Self::Extremes),
        ("latest", Self::Latest),
    ];

    /// The method of a name, matched exactly. The request parsers of C fall back to the default (average) for an
    /// unknown name; alert configuration rejects it.
    pub fn from_name(name: impl AsRef<[u8]>) -> Option<Self> {
        let name = name.as_ref();
        Self::NAMES
            .iter()
            .find(|(n, _)| n.as_bytes() == name)
            .map(|&(_, grouping)| grouping)
    }

    /// The name echoed in responses and stored by alerts.
    pub fn name(self) -> &'static str {
        Self::NAMES
            .iter()
            .find(|&&(_, grouping)| grouping == self)
            .map_or("average", |&(name, _)| name)
    }

    /// True for the four methods whose options are a [`Condition`]. Their answer is about the data, so the executor
    /// feeds them [`Point`](crate::Point)s and decides the `nonzero` visibility from the result.
    pub fn is_condition(self) -> bool {
        matches!(
            self,
            Self::PercentageOfSamples
                | Self::PercentageOfTime
                | Self::NumberOfFlaps
                | Self::NumberOfTimes
        )
    }

    /// Whether the request's options can be accepted: the APIs answer "Invalid time-group condition." if not.
    /// Methods without a condition take any options.
    pub fn check_options(self, options: impl AsRef<[u8]>) -> Result<(), InvalidCondition> {
        if self.is_condition() {
            Condition::parse(options)?;
        }
        Ok(())
    }

    pub fn tier_fetch(self) -> TierFetch {
        match self {
            Self::Min => TierFetch::Min,
            Self::Max => TierFetch::Max,
            Self::Sum => TierFetch::Sum,
            _ => TierFetch::Average,
        }
    }

    pub fn point_mode(self) -> PointMode {
        match self {
            Self::Sum => PointMode::Total,
            Self::NumberOfFlaps | Self::NumberOfTimes => PointMode::Hold,
            _ => PointMode::Linear,
        }
    }
}
