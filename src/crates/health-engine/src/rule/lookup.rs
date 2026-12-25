// SPDX-License-Identifier: GPL-3.0-or-later
//! The database query of an alert: `lookup: GROUP(CONDITION) AFTER OPTIONS... of DIMENSIONS`.

use super::file::Problems;
use crate::text::{split_word, trim};
use crate::{duration, number};

#[derive(Debug, Clone)]
pub struct Lookup {
    /// Seconds, relative to `before`. 0 means that there is no query.
    pub after: i32,
    pub before: i32,
    pub group: TimeGroup,
    pub comparison: Comparison,
    /// Not a number if the group needs none, or if the condition compares with something else.
    pub operand: f64,
    /// The condition as written, for the groups that have one.
    pub condition: Vec<u8>,
    pub dimension_group: DimensionGroup,
    pub source: DataSource,
    pub options: Options,
    pub dimensions: Vec<u8>,
}

impl Default for Lookup {
    fn default() -> Self {
        Self {
            after: 0,
            before: 0,
            group: TimeGroup::default(),
            comparison: Comparison::Equal,
            operand: 0.0,
            condition: Vec::new(),
            dimension_group: DimensionGroup::Sum,
            source: DataSource::Samples,
            options: Options::default(),
            dimensions: Vec::new(),
        }
    }
}

/// How the samples of a dimension become one number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeGroup(&'static str);

/// Per group its name and the other spellings.
const TIME_GROUPS: &[&[&str]] = &[
    &["average", "avg", "mean"],
    &["trimmed-mean1"],
    &["trimmed-mean2"],
    &["trimmed-mean3"],
    &["trimmed-mean5", "trimmed-mean"],
    &["trimmed-mean10"],
    &["trimmed-mean15"],
    &["trimmed-mean20"],
    &["trimmed-mean25"],
    &["incremental_sum", "incremental-sum"],
    &["median"],
    &["trimmed-median1"],
    &["trimmed-median2"],
    &["trimmed-median3"],
    &["trimmed-median5", "trimmed-median"],
    &["trimmed-median10"],
    &["trimmed-median15"],
    &["trimmed-median20"],
    &["trimmed-median25"],
    &["percentile25"],
    &["percentile50"],
    &["percentile75"],
    &["percentile80"],
    &["percentile90"],
    &["percentile95", "percentile"],
    &["percentile97"],
    &["percentile98"],
    &["percentile99"],
    &["min"],
    &["max"],
    &["sum"],
    &["stddev"],
    &["cv", "rsd", "coefficient-of-variation"],
    &["ses", "ema", "ewma"],
    &["des"],
    &["percentage-of-samples", "countif"],
    &["percentage-of-time"],
    &["number-of-flaps"],
    &["number-of-times"],
    &["extremes"],
    &["latest"],
];

impl Default for TimeGroup {
    fn default() -> Self {
        Self(TIME_GROUPS[0][0])
    }
}

impl TimeGroup {
    fn parse(name: &[u8]) -> Option<Self> {
        TIME_GROUPS
            .iter()
            .find(|names| names.iter().any(|n| n.as_bytes() == name))
            .map(|names| Self(names[0]))
    }

    pub fn name(self) -> &'static str {
        self.0
    }

    /// The number depends on a condition about the samples.
    pub fn has_condition(self) -> bool {
        matches!(
            self.0,
            "percentage-of-samples" | "percentage-of-time" | "number-of-flaps" | "number-of-times"
        )
    }

    /// The operand if the rule gives none.
    fn default_operand(self) -> f64 {
        match self.0 {
            "trimmed-mean5" | "trimmed-median5" => 5.0,
            "percentile95" => 95.0,
            _ if self.has_condition() => 0.0,
            _ => f64::NAN,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comparison {
    Equal,
    NotEqual,
    Greater,
    GreaterOrEqual,
    Less,
    LessOrEqual,
}

impl Comparison {
    pub fn name(self) -> &'static str {
        match self {
            Self::Equal => "=",
            Self::NotEqual => "!=",
            Self::Greater => ">",
            Self::GreaterOrEqual => ">=",
            Self::Less => "<",
            Self::LessOrEqual => "<=",
        }
    }
}

/// How the numbers of the dimensions become one, as the identity of a rule says it. With several of these words the query
/// takes another one: it has to use [`Lookup::options`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DimensionGroup {
    Sum,
    Min,
    Max,
    Average,
    /// The largest without the smallest.
    Range,
}

impl DimensionGroup {
    pub fn name(self) -> &'static str {
        match self {
            Self::Sum => "sum",
            Self::Min => "min",
            Self::Max => "max",
            Self::Average => "average",
            Self::Range => "min2max",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataSource {
    Samples,
    Percentages,
    Anomalies,
}

impl DataSource {
    pub fn name(self) -> &'static str {
        match self {
            Self::Samples => "samples",
            Self::Percentages => "percentages",
            Self::Anomalies => "anomalies",
        }
    }
}

/// Options of the query, with the bits of `RRDR_OPTIONS` in C.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Options(pub u64);

impl Options {
    const ABSOLUTE: Self = Self(1 << 2);
    const RANGE: Self = Self(1 << 3);
    const AVERAGE: Self = Self(1 << 4);
    const MIN: Self = Self(1 << 5);
    const MAX: Self = Self(1 << 6);
    const NULL_TO_ZERO: Self = Self(1 << 9);
    const PERCENTAGE: Self = Self(1 << 14);
    const NOT_ALIGNED: Self = Self(1 << 15);
    const MATCH_IDS: Self = Self(1 << 17);
    const MATCH_NAMES: Self = Self(1 << 18);
    const ANOMALY_BIT: Self = Self(1 << 21);

    /// In the order of C, without those that [`DimensionGroup`] and [`DataSource`] stand for.
    const NAMES: [(Self, &'static str); 5] = [
        (Self::ABSOLUTE, "absolute"),
        (Self::NULL_TO_ZERO, "null2zero"),
        (Self::NOT_ALIGNED, "unaligned"),
        (Self::MATCH_IDS, "match_ids"),
        (Self::MATCH_NAMES, "match_names"),
    ];

    /// An option of a `lookup` line. `sum` is one and changes nothing.
    fn parse(word: &[u8]) -> Option<Self> {
        Some(match word.to_ascii_lowercase().as_slice() {
            b"absolute" | b"abs" | b"absolute_sum" => Self::ABSOLUTE,
            b"min2max" => Self::RANGE,
            b"average" => Self::AVERAGE,
            b"min" => Self::MIN,
            b"max" => Self::MAX,
            b"sum" => Self::default(),
            b"null2zero" => Self::NULL_TO_ZERO,
            b"percentage" => Self::PERCENTAGE,
            b"unaligned" => Self::NOT_ALIGNED,
            b"anomaly-bit" => Self::ANOMALY_BIT,
            b"match-ids" | b"match_ids" => Self::MATCH_IDS,
            b"match-names" | b"match_names" => Self::MATCH_NAMES,
            _ => return None,
        })
    }

    fn has(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    pub(super) fn names(self) -> impl Iterator<Item = &'static str> {
        Self::NAMES
            .into_iter()
            .filter(move |(option, _)| self.has(*option))
            .map(|(_, name)| name)
    }
}

/// The number, or `None` if the condition is about gaps or the sample before.
type Condition = (Comparison, Option<f64>);

/// A condition as `src/web/api/queries/tg-expression.h` reads it. Without an operator it is an equality, without an
/// operand it is about 0.
fn condition(text: &[u8]) -> Option<Condition> {
    let text = trim(text);
    let (comparison, operand) = match text {
        [b'!', b'=' | b':', rest @ ..] | [b'!', rest @ ..] | [b'<', b'>', rest @ ..] => {
            (Comparison::NotEqual, rest)
        }
        [b'>', b'=' | b':', rest @ ..] => (Comparison::GreaterOrEqual, rest),
        [b'>', rest @ ..] => (Comparison::Greater, rest),
        [b'<', b'=' | b':', rest @ ..] => (Comparison::LessOrEqual, rest),
        [b'<', rest @ ..] => (Comparison::Less, rest),
        [b'=', b'=', rest @ ..] | [b'=' | b':', rest @ ..] => (Comparison::Equal, rest),
        _ => (Comparison::Equal, text),
    };

    let operand = trim(operand);
    let operand = match operand {
        [] => Some(0.0),
        [b'a'..=b'z' | b'A'..=b'Z', ..] => match operand.to_ascii_lowercase().as_slice() {
            b"gap" | b"nan" | b"null" | b"empty" | b"previous" | b"last" => None,
            _ => return None,
        },
        _ => {
            let unsigned = operand.strip_prefix(b"-").or(operand.strip_prefix(b"+"));
            let digits = unsigned.unwrap_or(operand);
            if !matches!(digits, [b'0'..=b'9', ..] | [b'.', b'0'..=b'9', ..]) {
                return None;
            }
            let (number, length) = number::read(operand);
            if length < operand.len() || !number.is_finite() {
                return None;
            }
            Some(number)
        }
    };
    Some((comparison, operand))
}

/// Reads the line into `lookup` and `every`, which the line sets too. If it has an error, what is read before it stays, as
/// in C; `false` tells so.
pub(super) fn read(
    line: &[u8],
    lookup: &mut Lookup,
    every: &mut i32,
    problems: &mut Problems<'_>,
) -> bool {
    *lookup = Lookup {
        group: lookup.group,
        operand: f64::NAN,
        ..Lookup::default()
    };
    *every = 0;

    let name = line.iter().position(|c| matches!(c, b' ' | b'('));
    let (name, rest) = line.split_at(name.unwrap_or(line.len()));
    let rest = rest.strip_prefix(b" ").unwrap_or(rest);
    if rest.is_empty() {
        let (line, file) = problems.place();
        problems.add(&[
            b"Health configuration invalid chart calculation at line ",
            &line,
            b" of file '",
            file,
            b"': expected group method followed by the 'after' time, but got '",
            name,
            b"'",
        ]);
        return false;
    }

    let group = TimeGroup::parse(name);
    lookup.group = group.unwrap_or_default();
    let Some(group) = group else {
        problems.here(&[b": invalid group method '", name, b"'"]);
        return false;
    };

    let rest = match rest.strip_prefix(b"(") {
        None => rest,
        Some(rest) => {
            let Some(end) = rest.iter().position(|c| *c == b')') else {
                problems.here(&[
                    b": missing closing parenthesis after aggregation method on '",
                    name,
                    b"'",
                ]);
                return false;
            };
            if !read_condition(trim(&rest[..end]), name, lookup, problems) {
                return false;
            }
            &rest[end + 1..]
        }
    };
    if lookup.operand.is_nan() && lookup.condition.is_empty() {
        lookup.operand = group.default_operand();
    }

    let (after, mut rest) = split_word(rest.strip_prefix(b" ").unwrap_or(rest));
    let Some(seconds) = duration::seconds(after) else {
        problems.here(&[b": invalid duration '", after, b"' after group method"]);
        return false;
    };
    lookup.after = seconds;
    *every = seconds.checked_abs().unwrap_or(0);

    while !rest.is_empty() {
        let word;
        (word, rest) = split_word(rest);
        let is_at = word.eq_ignore_ascii_case(b"at");

        if is_at || word.eq_ignore_ascii_case(b"every") {
            let value;
            (value, rest) = split_word(rest);
            match duration::seconds(value).filter(|seconds| is_at || *seconds >= 0) {
                Some(seconds) if is_at => lookup.before = seconds,
                Some(seconds) => *every = seconds,
                None => {
                    problems.here(&[
                        b": invalid duration '",
                        value,
                        b"' for '",
                        word,
                        b"' keyword",
                    ]);
                    return false;
                }
            }
        } else if word.eq_ignore_ascii_case(b"of") {
            // All that follows are the dimensions. ` foreach` ends them, and is then an unknown word.
            let end = rest
                .windows(b" foreach".len())
                .position(|part| part.eq_ignore_ascii_case(b" foreach"));
            if !rest.is_empty() && !rest.eq_ignore_ascii_case(b"all") {
                lookup.dimensions = rest[..end.unwrap_or(rest.len())].to_vec();
            }
            let Some(end) = end else { break };
            rest = &rest[end + 1..];
        } else if let Some(option) = Options::parse(word) {
            lookup.options.0 |= option.0;
        } else {
            problems.here(&[b": unknown keyword '", word, b"'"]);
        }
    }
    true
}

fn read_condition(
    text: &[u8],
    group: &[u8],
    lookup: &mut Lookup,
    problems: &mut Problems<'_>,
) -> bool {
    if text.is_empty() {
        return true;
    }
    let Some((comparison, operand)) = condition(text) else {
        problems.here(&[
            b": invalid condition '",
            text,
            b"' in aggregation method options on '",
            group,
            b"'",
        ]);
        return false;
    };

    if lookup.group.has_condition() {
        lookup.condition = text.to_vec();
    } else if operand.is_none() {
        problems.here(&[
            b": '",
            group,
            b"' takes a number, not the condition '",
            text,
            b"'",
        ]);
        return false;
    } else if comparison != Comparison::Equal {
        problems.here(&[
            b": '",
            group,
            b"' takes a plain number - the comparison in '",
            text,
            b"' is ignored",
        ]);
    }

    lookup.comparison = comparison;
    if let Some(operand) = operand
        && (lookup.group.has_condition() || text.iter().any(u8::is_ascii_digit))
    {
        lookup.operand = operand;
    }
    true
}

impl Lookup {
    /// Derives from the options how dimensions are added up and what is read.
    pub(super) fn finish(&mut self) {
        let has = |option| self.options.has(option);
        self.dimension_group = if has(Options::MIN) {
            DimensionGroup::Min
        } else if has(Options::MAX) {
            DimensionGroup::Max
        } else if has(Options::RANGE) {
            DimensionGroup::Range
        } else if has(Options::AVERAGE) {
            DimensionGroup::Average
        } else {
            DimensionGroup::Sum
        };
        self.source = if has(Options::PERCENTAGE) {
            DataSource::Percentages
        } else if has(Options::ANOMALY_BIT) {
            DataSource::Anomalies
        } else {
            DataSource::Samples
        };
    }
}
