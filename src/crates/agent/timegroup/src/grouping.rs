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

/// What the executor and the answers need to know about a grouping.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Traits {
    /// Every accepted name; answers echo the first.
    pub names: &'static [&'static str],
    pub method: Method,
    pub fetch: TierFetch,
    pub mode: PointMode,
    pub unit: Unit,
    /// A row stays right when some of its points are for much less time than others, so it may mix tiers.
    pub joins_tiers: bool,
}

/// How the points of a row are reduced. The numbers are percentages, which the request's `time_group_options`
/// override.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Method {
    Average,
    Min,
    Max,
    Sum,
    IncrementalSum,
    TrimmedMean(f64),
    Median(f64),
    Percentile(f64),
    Stddev,
    /// Coefficient of variation.
    Cv,
    /// Single exponential smoothing.
    Ses,
    /// Double exponential smoothing.
    Des,
    Extremes,
    Latest,
    PercentageOfSamples,
    PercentageOfTime,
    NumberOfFlaps,
    NumberOfTimes,
}

/// What a method reads from the request's `time_group_options`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptionKind {
    None,
    Percentage,
    /// A [`Condition`]: the answer is about the data, so the executor feeds [`Point`](crate::Point)s and decides
    /// the `nonzero` visibility from the result.
    Condition,
}

impl Method {
    pub const fn options(self) -> OptionKind {
        match self {
            Self::TrimmedMean(_) | Self::Median(_) | Self::Percentile(_) => OptionKind::Percentage,
            Self::PercentageOfSamples
            | Self::PercentageOfTime
            | Self::NumberOfFlaps
            | Self::NumberOfTimes => OptionKind::Condition,
            Self::Average
            | Self::Min
            | Self::Max
            | Self::Sum
            | Self::IncrementalSum
            | Self::Stddev
            | Self::Cv
            | Self::Ses
            | Self::Des
            | Self::Extremes
            | Self::Latest => OptionKind::None,
        }
    }
}

/// The units of an answer, seen from those of the metric.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Same,
    /// The sum of a rate is a volume.
    Volume,
    Percent,
    Flaps,
    Events,
}

impl Unit {
    /// The units that replace those of the metric, whatever they are.
    pub const fn replacement(self) -> Option<&'static str> {
        match self {
            Self::Same | Self::Volume => None,
            Self::Percent => Some("%"),
            Self::Flaps => Some("flaps"),
            Self::Events => Some("events"),
        }
    }
}

/// Makes [`TimeGrouping`] from one row per grouping, so that none can be without a part of its description.
macro_rules! groupings {
    ($($(#[$about:meta])* $grouping:ident [$($name:literal),+] =
        $method:expr, $fetch:ident, $mode:ident, $unit:ident, $joins:literal;)+) => {
        /// A time grouping method. The number in a variant's name is its built-in percentage.
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
        pub enum TimeGrouping {
            $($(#[$about])* $grouping,)+
        }

        impl TimeGrouping {
            /// Every accepted name with its method.
            pub const NAMES: &'static [(&'static str, Self)] = &[$($(($name, Self::$grouping),)+)+];

            pub const fn traits(self) -> Traits {
                match self {
                    $(Self::$grouping => Traits {
                        names: &[$($name),+],
                        method: $method,
                        fetch: TierFetch::$fetch,
                        mode: PointMode::$mode,
                        unit: Unit::$unit,
                        joins_tiers: $joins,
                    },)+
                }
            }
        }
    };
}

use Method as M;

// name [accepted names] = method, what is read of a tier's point, projection on a row, units, joins tiers
groupings! {
    #[default]
    Average ["average", "avg", "mean"] = M::Average, Average, Linear, Same, false;
    TrimmedMean1 ["trimmed-mean1"] = M::TrimmedMean(1.0), Average, Linear, Same, false;
    TrimmedMean2 ["trimmed-mean2"] = M::TrimmedMean(2.0), Average, Linear, Same, false;
    TrimmedMean3 ["trimmed-mean3"] = M::TrimmedMean(3.0), Average, Linear, Same, false;
    TrimmedMean5 ["trimmed-mean5", "trimmed-mean"] = M::TrimmedMean(5.0), Average, Linear, Same, false;
    TrimmedMean10 ["trimmed-mean10"] = M::TrimmedMean(10.0), Average, Linear, Same, false;
    TrimmedMean15 ["trimmed-mean15"] = M::TrimmedMean(15.0), Average, Linear, Same, false;
    TrimmedMean20 ["trimmed-mean20"] = M::TrimmedMean(20.0), Average, Linear, Same, false;
    TrimmedMean25 ["trimmed-mean25"] = M::TrimmedMean(25.0), Average, Linear, Same, false;
    IncrementalSum ["incremental_sum", "incremental-sum"] = M::IncrementalSum, Average, Linear, Same, true;
    Median ["median"] = M::Median(0.0), Average, Linear, Same, false;
    TrimmedMedian1 ["trimmed-median1"] = M::Median(1.0), Average, Linear, Same, false;
    TrimmedMedian2 ["trimmed-median2"] = M::Median(2.0), Average, Linear, Same, false;
    TrimmedMedian3 ["trimmed-median3"] = M::Median(3.0), Average, Linear, Same, false;
    TrimmedMedian5 ["trimmed-median5", "trimmed-median"] = M::Median(5.0), Average, Linear, Same, false;
    TrimmedMedian10 ["trimmed-median10"] = M::Median(10.0), Average, Linear, Same, false;
    TrimmedMedian15 ["trimmed-median15"] = M::Median(15.0), Average, Linear, Same, false;
    TrimmedMedian20 ["trimmed-median20"] = M::Median(20.0), Average, Linear, Same, false;
    TrimmedMedian25 ["trimmed-median25"] = M::Median(25.0), Average, Linear, Same, false;
    Percentile25 ["percentile25"] = M::Percentile(25.0), Average, Linear, Same, false;
    Percentile50 ["percentile50"] = M::Percentile(50.0), Average, Linear, Same, false;
    Percentile75 ["percentile75"] = M::Percentile(75.0), Average, Linear, Same, false;
    Percentile80 ["percentile80"] = M::Percentile(80.0), Average, Linear, Same, false;
    Percentile90 ["percentile90"] = M::Percentile(90.0), Average, Linear, Same, false;
    Percentile95 ["percentile95", "percentile"] = M::Percentile(95.0), Average, Linear, Same, false;
    Percentile97 ["percentile97"] = M::Percentile(97.0), Average, Linear, Same, false;
    Percentile98 ["percentile98"] = M::Percentile(98.0), Average, Linear, Same, false;
    Percentile99 ["percentile99"] = M::Percentile(99.0), Average, Linear, Same, false;
    Min ["min"] = M::Min, Min, Linear, Same, true;
    Max ["max"] = M::Max, Max, Linear, Same, true;
    Sum ["sum"] = M::Sum, Sum, Total, Volume, true;
    Stddev ["stddev"] = M::Stddev, Average, Linear, Same, false;
    /// Coefficient of variation.
    Cv ["cv", "rsd", "coefficient-of-variation"] = M::Cv, Average, Linear, Percent, false;
    /// Single exponential smoothing.
    Ses ["ses", "ema", "ewma"] = M::Ses, Average, Linear, Same, false;
    /// Double exponential smoothing.
    Des ["des"] = M::Des, Average, Linear, Same, false;
    PercentageOfSamples ["percentage-of-samples", "countif"] =
        M::PercentageOfSamples, Average, Linear, Percent, false;
    PercentageOfTime ["percentage-of-time"] = M::PercentageOfTime, Average, Linear, Percent, true;
    NumberOfFlaps ["number-of-flaps"] = M::NumberOfFlaps, Average, Hold, Flaps, true;
    NumberOfTimes ["number-of-times"] = M::NumberOfTimes, Average, Hold, Events, false;
    Extremes ["extremes"] = M::Extremes, Average, Linear, Same, true;
    Latest ["latest"] = M::Latest, Average, Linear, Same, true;
}

impl TimeGrouping {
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
        self.traits().names.first().copied().unwrap_or_default()
    }

    pub fn is_condition(self) -> bool {
        self.traits().method.options() == OptionKind::Condition
    }

    /// Whether the request's options can be accepted: the APIs answer "Invalid time-group condition." if not.
    /// Methods without a condition take any options.
    pub fn check_options(self, options: impl AsRef<[u8]>) -> Result<(), InvalidCondition> {
        if self.is_condition() {
            Condition::parse(options)?;
        }
        Ok(())
    }
}
