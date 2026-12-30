// SPDX-License-Identifier: GPL-3.0-or-later
//! What is asked, and the two windows that are compared.

use nd_base::Seconds;
use nd_query::{Options, Priority, QueryError, Role, Smoothing, TimeGrouping, Timeframe};

/// The most rows of one window of the Kolmogorov-Smirnov test.
const MAX_POINTS: usize = 10_000;
const DEFAULT_POINTS: usize = 500;
const MIN_POINTS: usize = 15;
/// A time within this distance of zero is relative.
const RELATIVE_MAX: Seconds = 3 * 365 * 86_400;

/// How metrics are scored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Method {
    /// How differently the metric moves in the two windows.
    #[default]
    Ks2,
    /// How far the average moved, weighed by the share of samples that are on that side of it.
    Volume,
    /// The anomaly rate of the highlighted window.
    AnomalyRate,
    /// The value of the metric over the highlighted window.
    Value,
}

impl Method {
    /// The `method` parameter; unknown names mean `ks2`.
    pub fn parse(name: &str) -> Self {
        match name {
            "volume" => Self::Volume,
            "anomaly-rate" => Self::AnomalyRate,
            "value" => Self::Value,
            _ => Self::Ks2,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Ks2 => "ks2",
            Self::Volume => "volume",
            Self::AnomalyRate => "anomaly-rate",
            Self::Value => "value",
        }
    }

    /// Whether a baseline window is compared with the highlighted one.
    pub(crate) fn has_baseline(self) -> bool {
        matches!(self, Self::Ks2 | Self::Volume)
    }
}

/// One request. The times and counts are the parameters as they came; [`Windows`] has what is made of
/// them.
///
/// The request layer owns the rules of the `options` parameter. C: when none is given they are
/// `unaligned|null2zero|nonzero` (what [`Request::new`] sets); else `unaligned|null2zero` are added to
/// the given ones; `percentage` adds `absolute`.
#[derive(Clone, Debug)]
pub struct Request {
    pub method: Method,
    /// `after` or `highlight_after`.
    pub after: Seconds,
    /// `before` or `highlight_before`.
    pub before: Seconds,
    pub baseline_after: Seconds,
    /// Up to three years from zero it is relative to `after`.
    pub baseline_before: Seconds,
    /// Rows of the highlighted window for `ks2`; 0 for 500.
    pub points: usize,
    /// The wall clock.
    pub now: Seconds,
    pub options: Options,
    /// `time_group` (v1 `group`).
    pub grouping: TimeGrouping,
    pub grouping_options: String,
    pub smoothing: Smoothing,
    /// A forced tier. One the metrics do not have is ignored.
    pub tier: Option<usize>,
    /// `timeout` in milliseconds; 0 for 5 minutes, and never under a second.
    pub timeout_ms: i64,
    /// `cardinality_limit`, or else `limit`; 0 for no limit.
    pub limit: usize,
    /// Keep the scores as measured, larger being stronger, also without the `raw` option. The MCP
    /// tools do.
    pub measured_scores: bool,
    /// The metrics are answered as C answers `value` and `anomaly-rate` of v2 and v3 with a filter of contexts,
    /// by one query of all of them: a metric without data scores 0, and a `percentage` is a share of the total of
    /// all of them. Without it each metric is alone: it has no score without data, and its share is 100 or 0.
    /// The other methods ignore it.
    pub as_one_query: bool,
    pub(crate) priority: Priority,
}

impl Request {
    pub fn new(method: Method, after: Seconds, before: Seconds, now: Seconds) -> Self {
        Self {
            method,
            after,
            before,
            baseline_after: 0,
            baseline_before: 0,
            points: 0,
            now,
            options: Options::UNALIGNED | Options::NULL2ZERO | Options::NONZERO,
            grouping: TimeGrouping::Average,
            grouping_options: String::new(),
            smoothing: Smoothing::default(),
            tier: None,
            timeout_ms: 0,
            limit: 0,
            measured_scores: false,
            as_one_query: false,
            priority: Priority::SynchronousFirst,
        }
    }

    pub(crate) fn timeout(&self) -> std::time::Duration {
        let ms = match self.timeout_ms {
            0 => 5 * 60 * 1000,
            ms => ms.max(1000),
        };
        std::time::Duration::from_millis(ms.unsigned_abs())
    }

    /// The options of the answer. The anomaly rate method implies `anomaly-bit`.
    pub(crate) fn answer_options(&self) -> Options {
        let mut options = self.options;
        if self.method == Method::AnomalyRate {
            options |= Options::ANOMALY_BIT;
        }
        options
    }

    /// Whether the metrics are scored together, as [`Request::as_one_query`] says.
    pub(crate) fn together(&self) -> bool {
        self.as_one_query && !self.method.has_baseline()
    }

    /// Whether values become shares. A `raw` answer keeps them: the one who sums the answers of several agents
    /// divides.
    pub(crate) fn shares(&self) -> bool {
        self.options.contains(Options::PERCENTAGE) && !self.options.contains(Options::RAW)
    }

    /// Whether a metric gets a score. A hidden one is only shown in the raw parts of a percentage, and never by
    /// `ks2`.
    pub(crate) fn scores(&self, role: Role) -> bool {
        match role {
            Role::Excluded => false,
            Role::Hidden => {
                self.options.contains(Options::PERCENTAGE | Options::RAW)
                    && self.method != Method::Ks2
            }
            Role::Named | Role::Selected => true,
        }
    }

    /// Whether the metric counts as looked at. One query of all metrics leaves hidden ones out, unless they are
    /// part of the total of a percentage.
    pub(crate) fn examines(&self, role: Role) -> bool {
        match role {
            Role::Excluded => false,
            Role::Hidden => !self.together() || self.options.contains(Options::PERCENTAGE),
            Role::Named | Role::Selected => true,
        }
    }

    /// Whether the metric is queried: for its score, or because it is a part of a percentage, which C reads
    /// also where it cannot count.
    pub(crate) fn reads(&self, role: Role) -> bool {
        self.scores(role) || (role == Role::Hidden && self.options.contains(Options::PERCENTAGE))
    }

    /// Whether the scores are replaced by their rank.
    pub(crate) fn spreads(&self) -> bool {
        !self.measured_scores
            && !self.options.contains(Options::RAW)
            && self.method != Method::Value
    }
}

/// A span of time, made absolute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub after: Seconds,
    pub before: Seconds,
}

impl Span {
    pub fn duration(self) -> Seconds {
        self.before - self.after
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Baseline {
    pub span: Span,
    /// The baseline is `2^shifts` times as long as the highlight.
    pub shifts: u32,
}

/// The windows a request stands for, as the answers report them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Windows {
    pub highlight: Span,
    /// Only for methods that have one. Its length was changed to a power of two times the highlight.
    pub baseline: Option<Baseline>,
    /// `points`: for methods with a baseline the number in effect, else what was asked.
    pub points: usize,
    /// An end was relative, so the answer must not be cached.
    pub relative: bool,
}

impl Windows {
    /// Fails as the APIs answer 400, with the error's text.
    pub fn new(request: &Request) -> Result<Self, Error> {
        let relative = |t: Seconds| (-RELATIVE_MAX..=RELATIVE_MAX).contains(&t);
        let absolute = |after, before| {
            let t = Timeframe::new(after, before, request.now);
            Span {
                after: t.after,
                before: t.before,
            }
        };
        let highlight = absolute(request.after, request.before);
        let mut windows = Self {
            highlight,
            baseline: None,
            points: request.points,
            relative: relative(request.after) || relative(request.before),
        };
        if highlight.before <= highlight.after {
            return Err(Error::InvalidTimeRange);
        }
        if !request.method.has_baseline() {
            return Ok(windows);
        }

        let mut points = if request.points == 0 {
            DEFAULT_POINTS
        } else {
            request.points
        };
        let end = if request.baseline_before <= RELATIVE_MAX {
            request.baseline_before.saturating_add(highlight.after)
        } else {
            request.baseline_before
        };
        let asked = absolute(request.baseline_after, end);
        if asked.before <= asked.after {
            return Err(Error::InvalidBaseline);
        }

        let ratio = (asked.duration() as f64 / highlight.duration() as f64).round() as u32;
        let mut shifts = match ratio {
            0 | 1 => 0,
            n => (n - 1).ilog2() + 1,
        };
        let too_many =
            |points: usize, shifts: u32| points > MAX_POINTS.checked_shr(shifts).unwrap_or(0);
        while shifts > 0 && too_many(points, shifts) {
            shifts -= 1;
        }
        while too_many(points, shifts) {
            points >>= 1;
        }
        if points < MIN_POINTS {
            return Err(Error::TooFewPoints);
        }

        windows.points = points;
        windows.baseline = Some(Baseline {
            span: Span {
                after: asked.before - (highlight.duration() << shifts),
                before: asked.before,
            },
            shifts,
        });
        Ok(windows)
    }

    /// Whether something kept from `first` to `last` has data for every window. C asks this of each
    /// context before it looks at the metrics in it; for a collected context `last` is never before the
    /// end of the window. C: `rrdcontext_retention_match()`.
    pub fn covered_by(&self, first: Seconds, last: Seconds, collected: bool) -> bool {
        let covers = |span: Span| {
            let last = if collected {
                last.max(span.before)
            } else {
                last
            };
            first.saturating_sub(2) <= span.before && last.saturating_add(2) >= span.after
        };
        covers(self.highlight) && self.baseline.is_none_or(|b| covers(b.span))
    }
}

/// Why there is no answer. The text is what C writes in `{"error": ...}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// 400.
    InvalidTimeRange,
    /// 400.
    InvalidBaseline,
    /// 400.
    TooFewPoints,
    /// A query failed: 400 for the condition and the window, 504 on time out, 499 when cancelled,
    /// else 500.
    Query(QueryError),
}

impl From<QueryError> for Error {
    fn from(error: QueryError) -> Self {
        Self::Query(error)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidTimeRange => f.write_str("Invalid selected time-range."),
            Self::InvalidBaseline => f.write_str("Invalid baseline time-range."),
            Self::TooFewPoints => f.write_str("Too few points available, at least 15 are needed."),
            Self::Query(QueryError::Timeout) => f.write_str("timed out"),
            Self::Query(QueryError::Cancelled) => f.write_str("interrupted"),
            Self::Query(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for Error {}
