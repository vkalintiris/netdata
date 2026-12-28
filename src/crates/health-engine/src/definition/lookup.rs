// SPDX-License-Identifier: GPL-3.0-or-later
//! What the database query of an alert is, but for its time: `lookup: GROUP(CONDITION) AFTER OPTIONS... of DIMENSIONS`.

use super::file::Problems;
use super::words::{split_word, trim};
use super::{Definition, duration};
use crate::number;

#[derive(Debug, Clone)]
pub struct Lookup {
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

impl Lookup {
    /// What the query has to know besides the group: a condition about the samples, or a number.
    pub fn condition_of_query(&self) -> Vec<u8> {
        if !self.condition.is_empty() {
            return self.condition.clone();
        }
        let comparison = match self.group {
            // a rule without a condition compares with a number all the same
            group if group.has_condition() => self.comparison.name(),
            group if group.has_operand() => "",
            _ => return Vec::new(),
        };
        format!("{comparison}{:.6}", self.operand).into_bytes()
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
    pub(super) fn parse(name: &[u8]) -> Option<Self> {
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

    /// The number depends on another number of the rule. The groups that have one in their names take none, as in C.
    pub(super) fn has_operand(self) -> bool {
        matches!(self.0, "trimmed-mean5" | "trimmed-median5" | "percentile95")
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

/// Declares a setting of `lookup` with the names of its values. The database has the place of a value in this list as a number, so
/// a new one goes to the end.
macro_rules! numbered {
    ($(#[$about:meta])* $type:ident { $($(#[$what:meta])* $value:ident = $name:literal,)* }) => {
        $(#[$about])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $type {
            $($(#[$what])* $value,)*
        }

        impl $type {
            const ALL: &[Self] = &[$(Self::$value,)*];

            pub(super) fn parse(name: &[u8]) -> Option<Self> {
                let mut all = Self::ALL.iter().copied();
                all.find(|value| value.name().as_bytes() == name)
            }

            pub fn name(self) -> &'static str {
                match self {
                    $(Self::$value => $name,)*
                }
            }

            pub fn number(self) -> i32 {
                self as i32
            }

            /// The first value also stands for a number that is unknown.
            pub(crate) fn of_number(number: u8) -> Self {
                let value = Self::ALL.get(usize::from(number));
                *value.unwrap_or(&Self::ALL[0])
            }
        }
    };
}

numbered!(Comparison {
    Equal = "=",
    NotEqual = "!=",
    Greater = ">",
    Less = "<",
    GreaterOrEqual = ">=",
    LessOrEqual = "<=",
});

numbered!(
    /// How the numbers of the dimensions become one, as the identity of a rule says it. With several of these words the query
    /// takes another one: it has to use [`Lookup::options`].
    DimensionGroup {
        Sum = "sum",
        Min = "min",
        Max = "max",
        Average = "average",
        /// The largest without the smallest.
        Range = "min2max",
    }
);

numbered!(DataSource {
    Samples = "samples",
    Percentages = "percentages",
    Anomalies = "anomalies",
});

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

    /// What [`DimensionGroup`] and [`DataSource`] stand for.
    const OVERLAPPING: u64 = Self::RANGE.0
        | Self::AVERAGE.0
        | Self::MIN.0
        | Self::MAX.0
        | Self::PERCENTAGE.0
        | Self::ANOMALY_BIT.0;

    /// The bits and names of `src/web/api/maps/rrdr_options.c`, in its order. The configuration page takes all of them.
    const NAMES: &[(u32, &[&str])] = &[
        (0, &["nonzero"]),
        (1, &["flip", "reversed", "reverse"]),
        (12, &["jsonwrap"]),
        (3, &["min2max"]),
        (4, &["average"]),
        (5, &["min"]),
        (6, &["max"]),
        (8, &["ms", "milliseconds"]),
        (2, &["absolute", "abs", "absolute_sum", "absolute-sum"]),
        (16, &["display_absolute", "display-absolute"]),
        (7, &["seconds"]),
        (9, &["null2zero"]),
        (10, &["objectrows"]),
        (11, &["google_json", "google-json"]),
        (14, &["percentage"]),
        (15, &["unaligned"]),
        (17, &["match_ids", "match-ids"]),
        (18, &["match_names", "match-names"]),
        (21, &["anomaly-bit"]),
        (24, &["selected-tier"]),
        (22, &["raw"]),
        (23, &["jw-anomaly-rates"]),
        (19, &["natural-points"]),
        (20, &["virtual-points"]),
        (25, &["all-dimensions"]),
        (26, &["details"]),
        (27, &["debug", "plan"]),
        (28, &["minify"]),
        (29, &["group-by-labels"]),
        (13, &["label-quotes"]),
        (30, &["minimal-stats", "minimal"]),
        (31, &["long-json-keys", "long-keys"]),
        (32, &["mcp-info"]),
        (33, &["rfc3339"]),
        (34, &["cardinality-limit-all"]),
    ];

    /// The option of a name, none if it is not known.
    pub(super) fn named(name: &[u8]) -> Self {
        let has_name = |names: &[&str]| names.iter().any(|n| n.as_bytes() == name);
        let option = Self::NAMES.iter().find(|(_, names)| has_name(names));
        option.map_or(Self::default(), |(bit, _)| Self(1 << bit))
    }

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

    pub(crate) fn names(self) -> impl Iterator<Item = &'static str> {
        Self::NAMES
            .iter()
            .filter(move |(bit, _)| self.0 >> bit & 1 != 0)
            .map(|(_, names)| names[0])
    }

    pub fn text(self) -> String {
        self.names().collect::<Vec<_>>().join(" ")
    }

    /// Without those that [`DimensionGroup`] and [`DataSource`] stand for.
    pub fn without_overlapping(self) -> Self {
        Self(self.0 & !Self::OVERLAPPING)
    }
}

/// The number, or `None` if the condition is about gaps or the sample before.
pub(super) type Condition = (Comparison, Option<f64>);

/// A condition as `src/web/api/queries/tg-expression.h` reads it. Without an operator it is an equality, without an
/// operand it is about 0.
pub(super) fn condition(text: &[u8]) -> Option<Condition> {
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

/// Reads the line, which also says how often to evaluate. If it has an error, what is read before it stays, as
/// in C; `false` tells so.
pub(super) fn read(line: &[u8], definition: &mut Definition, problems: &mut Problems<'_>) -> bool {
    let Definition { rule, lookup, .. } = definition;
    *lookup = Lookup {
        group: lookup.group,
        operand: f64::NAN,
        ..Lookup::default()
    };
    (rule.after, rule.before, rule.every) = (0, 0, 0);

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
    rule.after = seconds;
    rule.every = seconds.checked_abs().unwrap_or(0);

    while !rest.is_empty() {
        let word;
        (word, rest) = split_word(rest);
        let is_at = word.eq_ignore_ascii_case(b"at");

        if is_at || word.eq_ignore_ascii_case(b"every") {
            let value;
            (value, rest) = split_word(rest);
            match duration::seconds(value).filter(|seconds| is_at || *seconds >= 0) {
                Some(seconds) if is_at => rule.before = seconds,
                Some(seconds) => rule.every = seconds,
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
    /// The inverse of [`Self::finish`], for rules that name the group and the source.
    pub(super) fn set_overlapping_options(&mut self) {
        let group = match self.dimension_group {
            DimensionGroup::Sum => Options::default(),
            DimensionGroup::Min => Options::MIN,
            DimensionGroup::Max => Options::MAX,
            DimensionGroup::Average => Options::AVERAGE,
            DimensionGroup::Range => Options::RANGE,
        };
        let source = match self.source {
            DataSource::Samples => Options::default(),
            DataSource::Percentages => Options::PERCENTAGE,
            DataSource::Anomalies => Options::ANOMALY_BIT,
        };
        self.options = Options(self.options.without_overlapping().0 | group.0 | source.0);
    }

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
