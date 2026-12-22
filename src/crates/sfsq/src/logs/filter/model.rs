//! The logs query of the new operations, as plain values, and its
//! validation into a [`FilterPlan`].

use std::ops::Range;

use super::level::{Level, LevelSet};

const NS_PER_S: i64 = 1_000_000_000;

/// What a query matches: the records of a window that meet every condition
/// and the free text.
#[derive(Debug, Clone, PartialEq)]
pub struct LogsFilter {
    /// The window `[after, before)`, in whole seconds.
    pub after: i64,
    pub before: i64,
    /// Conditions that must all hold.
    pub conditions: Vec<Condition>,
    pub text: Option<Text>,
}

/// One condition on one key: a stored path (`attributes.<k>`, `body`,
/// `severity_text`, ...), a per-row column (`trace_id`, `span_id`) or the
/// derived `level`.
#[derive(Debug, Clone, PartialEq)]
pub struct Condition {
    pub key: String,
    pub operator: Operator,
}

/// The operator of a condition. In `In` and `NotIn` a `None` stands for "no
/// value": `In([None])` selects the records without the key, `NotIn([None])`
/// those with it.
#[derive(Debug, Clone, PartialEq)]
pub enum Operator {
    /// A value of the key is one of these (or the key is missing, for `None`).
    In(Vec<Option<String>>),
    /// The negation of [`Operator::In`]: a record without the key matches
    /// unless `None` is listed.
    NotIn(Vec<Option<String>>),
    /// A value of the key contains this, without case.
    Contains(String),
    /// A value of the key matches this regular expression as a whole.
    Regex(String),
    /// A value of the key, read as a number, compares so; a value that is
    /// not a number does not match. For `level`, a level name.
    Gt(String),
    Gte(String),
    Lt(String),
    Lte(String),
}

/// Free text over values, never over field names.
#[derive(Debug, Clone, PartialEq)]
pub struct Text {
    pub value: String,
    pub matching: TextMatch,
    pub scope: TextScope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextMatch {
    /// A substring of a value, without case.
    Contains,
    /// A whole value, exactly.
    Equals,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextScope {
    /// The values of `body` and of every `body.<path>`.
    Body,
    /// The values of every field.
    All,
}

/// The part of a query a validation error, or an answer of how a part was
/// evaluated, refers to. Ordered as an answer lists them: the window, the
/// conditions in order, then the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum At {
    Window,
    /// The condition at this index of [`LogsFilter::conditions`].
    Condition(usize),
    Text,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterErrorCode {
    InvalidWindow,
    UnknownKey,
    OperatorNotAllowed,
    RepeatedCondition,
    NoValues,
    InvalidNumber,
    InvalidRegex,
    InvalidId,
    UnknownLevel,
    EmptyTerm,
}

/// A query that cannot be evaluated, and where.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct FilterError {
    pub at: At,
    pub code: FilterErrorCode,
    pub message: String,
}

fn error(at: At, code: FilterErrorCode, message: impl Into<String>) -> FilterError {
    FilterError {
        at,
        code,
        message: message.into(),
    }
}

/// A validated query, ready to evaluate against files and tails
/// ([`FilterPlan::evaluate_indexed`], [`FilterPlan::evaluate_tail`]).
#[derive(Debug, Clone)]
pub struct FilterPlan {
    pub(super) window_ns: Range<i64>,
    pub(super) conditions: Vec<Planned>,
    pub(super) text: Option<PlannedText>,
}

impl FilterPlan {
    /// The window in nanoseconds, `[after, before)`.
    pub fn window_ns(&self) -> Range<i64> {
        self.window_ns.clone()
    }

    /// The same plan over a narrower window in nanoseconds: what a page
    /// evaluates a part over once it knows which rows it can still take.
    pub fn with_window(&self, window_ns: Range<i64>) -> FilterPlan {
        FilterPlan {
            window_ns,
            conditions: self.conditions.clone(),
            text: self.text.clone(),
        }
    }

    /// Whether the query has free text: a file is then searched through its
    /// dictionaries, about half of its bytes.
    pub fn has_text(&self) -> bool {
        self.text.is_some()
    }

    /// The key of each condition, in the order of the query.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.conditions.iter().map(|c| c.key.as_str())
    }
}

/// The most the compiled patterns and `contains` terms of one filter take
/// together, in the regex crate's measure: what the crate allows one. They
/// are compiled for every file read, so a filter of many costs no more than
/// a filter of one may.
const PATTERNS_MAX_BYTES: usize = 10 * 1024 * 1024;

#[derive(Debug, Clone)]
pub(super) struct Planned {
    pub(super) key: String,
    pub(super) target: Target,
}

/// What a condition selects, in the terms the evaluation resolves.
#[derive(Debug, Clone)]
pub(super) enum Target {
    /// The records with a value of `field` that `matcher` selects (none
    /// when `None`), or without the field when `missing`; all inverted
    /// within the window when `negated`.
    Field {
        field: String,
        matcher: Option<sfst::PlanMatcher>,
        missing: bool,
        negated: bool,
    },
    TraceIds(Vec<sfst::TraceId>),
    SpanIds(Vec<sfst::SpanId>),
    /// The records whose level is in `levels`, inverted when `negated`.
    Level {
        levels: LevelSet,
        negated: bool,
    },
}

#[derive(Debug, Clone)]
pub(super) struct PlannedText {
    pub(super) exact: Vec<String>,
    pub(super) prefixes: Vec<String>,
    pub(super) matcher: sfst::PlanMatcher,
}

/// What a key of a condition names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyKind {
    /// A stored path: `attributes.<k>`, `body`, `severity_text`, ...
    Field,
    /// The per-row trace id column.
    TraceId,
    /// The per-row span id column.
    SpanId,
    /// The derived level.
    Level,
}

/// Operators that may appear once per key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    Membership,
    Contains,
    Regex,
    LowerBound,
    UpperBound,
}

/// What `key` names, or `None` when it is not a key a query can use.
pub fn key_kind(key: &str) -> Option<KeyKind> {
    match key {
        "trace_id" => return Some(KeyKind::TraceId),
        "span_id" => return Some(KeyKind::SpanId),
        "level" => return Some(KeyKind::Level),
        "scope.name" | "scope.version" | "body" | "severity_text" | "severity_number"
        | "event_name" => return Some(KeyKind::Field),
        _ => {}
    }
    for prefix in [
        "resource.attributes.",
        "scope.attributes.",
        "attributes.",
        "body.",
    ] {
        if let Some(rest) = key.strip_prefix(prefix)
            && !rest.is_empty()
        {
            return Some(KeyKind::Field);
        }
    }
    None
}

impl Operator {
    fn name(&self) -> &'static str {
        match self {
            Operator::In(_) => "in",
            Operator::NotIn(_) => "not_in",
            Operator::Contains(_) => "contains",
            Operator::Regex(_) => "regex",
            Operator::Gt(_) => "gt",
            Operator::Gte(_) => "gte",
            Operator::Lt(_) => "lt",
            Operator::Lte(_) => "lte",
        }
    }

    fn family(&self) -> Family {
        match self {
            Operator::In(_) | Operator::NotIn(_) => Family::Membership,
            Operator::Contains(_) => Family::Contains,
            Operator::Regex(_) => Family::Regex,
            Operator::Gt(_) | Operator::Gte(_) => Family::LowerBound,
            Operator::Lt(_) | Operator::Lte(_) => Family::UpperBound,
        }
    }

    /// The comparison and its operand, for the four comparisons.
    fn comparison(&self) -> Option<(sfst::NumberCmp, &str)> {
        match self {
            Operator::Gt(v) => Some((sfst::NumberCmp::Gt, v)),
            Operator::Gte(v) => Some((sfst::NumberCmp::Gte, v)),
            Operator::Lt(v) => Some((sfst::NumberCmp::Lt, v)),
            Operator::Lte(v) => Some((sfst::NumberCmp::Lte, v)),
            _ => None,
        }
    }
}

/// A numeric operand: an integer stays an integer, so that it compares
/// exactly; otherwise a finite decimal or exponent number.
pub(super) fn parse_number(value: &str) -> Option<sfst::NumberValue> {
    if let Ok(n) = value.parse::<i64>() {
        return Some(sfst::NumberValue::Int(n));
    }
    let f: f64 = value.parse().ok()?;
    f.is_finite().then_some(sfst::NumberValue::Float(f))
}

/// The bytes of a hex id of exactly `N` bytes, either case.
fn parse_hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    // `from_str_radix` alone would take a sign.
    if text.len() != 2 * N || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; N];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

impl LogsFilter {
    /// Validate the query. The first problem found is the error; it names
    /// the condition (or the window, or the text) it is in.
    pub fn plan(&self) -> Result<FilterPlan, FilterError> {
        let window_ns = match (
            self.after.checked_mul(NS_PER_S),
            self.before.checked_mul(NS_PER_S),
        ) {
            (Some(after), Some(before)) if after < before => after..before,
            _ => {
                return Err(error(
                    At::Window,
                    FilterErrorCode::InvalidWindow,
                    format!(
                        "the window [{}, {}) is empty or out of range",
                        self.after, self.before
                    ),
                ));
            }
        };

        let pattern_bytes = PATTERNS_MAX_BYTES / self.patterns().max(1);
        let mut seen: Vec<(&str, Family)> = Vec::new();
        let mut conditions = Vec::with_capacity(self.conditions.len());
        for (i, condition) in self.conditions.iter().enumerate() {
            let at = At::Condition(i);
            let key = condition.key.as_str();
            let Some(kind) = key_kind(key) else {
                return Err(error(
                    at,
                    FilterErrorCode::UnknownKey,
                    format!("`{key}` is not a key that can be filtered"),
                ));
            };
            let family = condition.operator.family();
            if seen.contains(&(key, family)) {
                return Err(error(
                    at,
                    FilterErrorCode::RepeatedCondition,
                    format!(
                        "`{key}` has a second `{}` condition of the same kind",
                        condition.operator.name()
                    ),
                ));
            }
            seen.push((key, family));
            let target = match kind {
                KeyKind::Field => field_target(at, key, &condition.operator, pattern_bytes)?,
                KeyKind::TraceId => {
                    let ids = id_values::<16>(at, key, &condition.operator)?;
                    Target::TraceIds(ids.into_iter().map(sfst::TraceId::from).collect())
                }
                KeyKind::SpanId => {
                    let ids = id_values::<8>(at, key, &condition.operator)?;
                    Target::SpanIds(ids.into_iter().map(sfst::SpanId::from).collect())
                }
                KeyKind::Level => level_target(at, &condition.operator)?,
            };
            conditions.push(Planned {
                key: key.to_string(),
                target,
            });
        }

        let text = match &self.text {
            None => None,
            Some(text) => {
                if text.value.is_empty() {
                    return Err(error(
                        At::Text,
                        FilterErrorCode::EmptyTerm,
                        "the free text is empty",
                    ));
                }
                let (exact, prefixes) = match text.scope {
                    TextScope::Body => (vec!["body".to_string()], vec!["body.".to_string()]),
                    TextScope::All => (Vec::new(), vec![String::new()]),
                };
                let matcher = match text.matching {
                    TextMatch::Contains => {
                        if sfst::ContainsMatcher::within(&text.value, pattern_bytes).is_none() {
                            return Err(error(
                                At::Text,
                                FilterErrorCode::EmptyTerm,
                                "the free text cannot be searched",
                            ));
                        }
                        sfst::PlanMatcher::Contains(text.value.clone())
                    }
                    TextMatch::Equals => sfst::PlanMatcher::Tokens {
                        exact: vec![text.value.clone()],
                        patterns: Vec::new(),
                    },
                };
                Some(PlannedText {
                    exact,
                    prefixes,
                    matcher,
                })
            }
        };

        Ok(FilterPlan {
            window_ns,
            conditions,
            text,
        })
    }

    /// How many regular expressions and `contains` terms the filter has.
    fn patterns(&self) -> usize {
        let mut n = 0;
        for condition in &self.conditions {
            n += usize::from(matches!(
                condition.operator,
                Operator::Regex(_) | Operator::Contains(_)
            ));
        }
        let text = self.text.as_ref();
        n + usize::from(text.is_some_and(|t| matches!(t.matching, TextMatch::Contains)))
    }
}

/// The values of an `in` or `not_in`, refusing an empty list.
fn membership<'o>(
    at: At,
    key: &str,
    values: &'o [Option<String>],
) -> Result<&'o [Option<String>], FilterError> {
    if values.is_empty() {
        return Err(error(
            at,
            FilterErrorCode::NoValues,
            format!("the condition on `{key}` lists no values"),
        ));
    }
    Ok(values)
}

/// `pattern_bytes`: the most a compiled pattern or term may take.
fn field_target(
    at: At,
    key: &str,
    operator: &Operator,
    pattern_bytes: usize,
) -> Result<Target, FilterError> {
    let (matcher, missing, negated) = match operator {
        Operator::In(values) | Operator::NotIn(values) => {
            let mut exact = Vec::new();
            let mut missing = false;
            for value in membership(at, key, values)? {
                match value {
                    Some(value) => exact.push(value.clone()),
                    None => missing = true,
                }
            }
            let matcher = (!exact.is_empty()).then_some(sfst::PlanMatcher::Tokens {
                exact,
                patterns: Vec::new(),
            });
            (matcher, missing, matches!(operator, Operator::NotIn(_)))
        }
        Operator::Contains(term) => {
            if term.is_empty() {
                return Err(error(
                    at,
                    FilterErrorCode::EmptyTerm,
                    format!("the `contains` condition on `{key}` is empty"),
                ));
            }
            let matcher = sfst::PlanMatcher::Contains(term.clone());
            if sfst::ContainsMatcher::within(term, pattern_bytes).is_none() {
                return Err(error(
                    at,
                    FilterErrorCode::EmptyTerm,
                    format!("the `contains` condition on `{key}` cannot be searched"),
                ));
            }
            (Some(matcher), false, false)
        }
        Operator::Regex(source) => {
            if let Err(e) = sfst::compile_pattern_within(source, pattern_bytes) {
                return Err(error(
                    at,
                    FilterErrorCode::InvalidRegex,
                    format!("the regular expression on `{key}` does not compile: {e}"),
                ));
            }
            let matcher = sfst::PlanMatcher::Tokens {
                exact: Vec::new(),
                patterns: vec![source.clone()],
            };
            (Some(matcher), false, false)
        }
        Operator::Gt(_) | Operator::Gte(_) | Operator::Lt(_) | Operator::Lte(_) => {
            let (cmp, value) = operator.comparison().expect("a comparison");
            let Some(number) = parse_number(value) else {
                return Err(error(
                    at,
                    FilterErrorCode::InvalidNumber,
                    format!("`{value}` in the condition on `{key}` is not a number"),
                ));
            };
            let matcher = sfst::PlanMatcher::Number {
                cmp,
                values: vec![number],
            };
            (Some(matcher), false, false)
        }
    };
    Ok(Target::Field {
        field: key.to_string(),
        matcher,
        missing,
        negated,
    })
}

/// The ids of an `in` on `trace_id` or `span_id`, the only operator these
/// keys take.
fn id_values<const N: usize>(
    at: At,
    key: &str,
    operator: &Operator,
) -> Result<Vec<[u8; N]>, FilterError> {
    let Operator::In(values) = operator else {
        return Err(error(
            at,
            FilterErrorCode::OperatorNotAllowed,
            format!("`{key}` takes only `in`, not `{}`", operator.name()),
        ));
    };
    let mut ids = Vec::new();
    for value in membership(at, key, values)? {
        let Some(text) = value else {
            return Err(error(
                at,
                FilterErrorCode::InvalidId,
                format!("`{key}` takes ids, not null"),
            ));
        };
        let Some(id) = parse_hex::<N>(text) else {
            return Err(error(
                at,
                FilterErrorCode::InvalidId,
                format!(
                    "`{text}` is not a `{key}`: {} hexadecimal digits are expected",
                    2 * N
                ),
            ));
        };
        ids.push(id);
    }
    Ok(ids)
}

fn level_target(at: At, operator: &Operator) -> Result<Target, FilterError> {
    let unknown_level = |value: &str| {
        error(
            at,
            FilterErrorCode::UnknownLevel,
            format!("`{value}` is not a level"),
        )
    };
    let mut levels = LevelSet::default();
    match operator {
        Operator::In(values) | Operator::NotIn(values) => {
            for value in membership(at, "level", values)? {
                match value.as_deref() {
                    None => levels.insert_null(),
                    Some("unknown") => levels.insert_unknown(),
                    Some(name) => {
                        let level = Level::from_name(name).ok_or_else(|| unknown_level(name))?;
                        levels.insert_level(level);
                    }
                }
            }
            Ok(Target::Level {
                levels,
                negated: matches!(operator, Operator::NotIn(_)),
            })
        }
        Operator::Gt(_) | Operator::Gte(_) | Operator::Lt(_) | Operator::Lte(_) => {
            let (cmp, value) = operator.comparison().expect("a comparison");
            let bound = Level::from_name(value).ok_or_else(|| unknown_level(value))?;
            for level in Level::ALL {
                let hit = match cmp {
                    sfst::NumberCmp::Gt => level > bound,
                    sfst::NumberCmp::Gte => level >= bound,
                    sfst::NumberCmp::Lt => level < bound,
                    sfst::NumberCmp::Lte => level <= bound,
                    sfst::NumberCmp::Eq => level == bound,
                };
                if hit {
                    levels.insert_level(level);
                }
            }
            Ok(Target::Level {
                levels,
                negated: false,
            })
        }
        Operator::Contains(_) | Operator::Regex(_) => Err(error(
            at,
            FilterErrorCode::OperatorNotAllowed,
            format!("`level` does not take `{}`", operator.name()),
        )),
    }
}
