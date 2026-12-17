//! Evaluating a [`FilterPlan`] over one part of the data: an indexed part
//! (a sealed file or an indexed chunk of a WAL) or a WAL tail.
//!
//! Each condition is lowered to a few primitive position sets (the values of
//! a field a matcher selects, a field's presence, free text, an id column,
//! the level classes of the two severity fields). An indexed part resolves
//! them from its bitmaps and dictionaries through the trace plan (one
//! compilation for all, so their row-block reads share one pass); a tail
//! resolves them with a row scan that applies the same value comparator
//! ([`sfst::PlanValueTest`]) and the same level table. The combination of
//! those sets into each condition's set, which holds the meaning of `null`,
//! of `not_in` and of `level`, is one function for both.

use std::ops::Range;

use super::level::{Level, LevelSet, level_of_number, level_of_text};
use super::model::{At, FilterPlan, PlannedText, Target};
use crate::logs::WalScan;

/// How a condition was answered in one part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answered {
    /// From the index: bitmaps, or lookups of listed values in a field's
    /// sorted values.
    Index,
    /// By reading rows: a walk of a high class field's values and the row
    /// blocks they are in, a per-row column, or a WAL tail's rows.
    Rows,
}

/// A condition's matches in one part.
#[derive(Debug, Clone)]
pub struct ConditionMatch {
    pub key: String,
    /// The positions of the window that meet the condition.
    pub positions: sfst::PositionSet,
    pub answered: Answered,
}

/// The matches of a [`FilterPlan`] in one part, kept per condition so that a
/// caller can leave out the conditions of one key
/// ([`matched_without`](Self::matched_without)).
///
/// A position is a row's place in the part: its position in a sealed file or
/// an indexed chunk, its insertion index in a tail scan.
#[derive(Debug, Clone)]
pub struct PartMatch {
    scope: sfst::PositionSet,
    conditions: Vec<ConditionMatch>,
    text: Option<ConditionMatch>,
}

impl PartMatch {
    /// The positions of the window.
    pub fn scope(&self) -> &sfst::PositionSet {
        &self.scope
    }

    /// Per condition of the query, in its order.
    pub fn conditions(&self) -> &[ConditionMatch] {
        &self.conditions
    }

    pub fn text(&self) -> Option<&ConditionMatch> {
        self.text.as_ref()
    }

    /// The positions of the window that meet every condition and the text.
    pub fn matched(&self) -> sfst::PositionSet {
        self.matched_except(None)
    }

    /// [`matched`](Self::matched) without the conditions on `key` (the text
    /// is kept): what the values of `key` are counted under.
    pub fn matched_without(&self, key: &str) -> sfst::PositionSet {
        self.matched_except(Some(key))
    }

    fn matched_except(&self, key: Option<&str>) -> sfst::PositionSet {
        let mut set = self.scope.clone();
        for condition in &self.conditions {
            if Some(condition.key.as_str()) != key {
                set.and_assign(&condition.positions);
            }
        }
        if let Some(text) = &self.text {
            set.and_assign(&text.positions);
        }
        set
    }

    /// Narrow the matches of an indexed part to `window_ns`, a window inside
    /// the one they were evaluated over: they become what evaluating the
    /// plan over `window_ns` finds in `reader`, the part they are of. One
    /// evaluation can then serve a caller that learns its window only after
    /// reading the part.
    pub fn narrow_indexed(
        &mut self,
        reader: &sfst::IndexReader<'_>,
        window_ns: Range<i64>,
    ) -> Result<(), FilterEvalError> {
        let (lo, hi) = reader.range_positions(window_ns)?;
        self.narrow(&sfst::PositionSet::range(lo, hi, self.scope.universe()));
        Ok(())
    }

    /// [`narrow_indexed`](Self::narrow_indexed) for the matches of a tail
    /// scan.
    pub fn narrow_tail(&mut self, scan: &WalScan, window_ns: Range<i64>) {
        self.narrow(&tail_scope(scan, &window_ns));
    }

    /// Every set is the positions of the window that meet a test of the
    /// record alone, so the positions of a window inside it are its
    /// intersection with that window's positions.
    fn narrow(&mut self, scope: &sfst::PositionSet) {
        self.scope.and_assign(scope);
        for condition in &mut self.conditions {
            condition.positions.and_assign(scope);
        }
        if let Some(text) = &mut self.text {
            text.positions.and_assign(scope);
        }
    }

    /// How each condition and the text were answered in this part.
    pub fn answers(&self) -> Vec<(At, Answered)> {
        let mut answers = Vec::with_capacity(self.conditions.len() + 1);
        for (i, condition) in self.conditions.iter().enumerate() {
            answers.push((At::Condition(i), condition.answered));
        }
        if let Some(text) = &self.text {
            answers.push((At::Text, text.answered));
        }
        answers
    }
}

/// A failure to evaluate a plan over a part.
#[derive(Debug, thiserror::Error)]
pub enum FilterEvalError {
    #[error(transparent)]
    Index(#[from] sfst::Error),
    /// A condition on `trace_id` or `span_id` over a tail scan made without
    /// its ids ([`WalScan::scan_flattened_range_file`]).
    #[error("the tail scan did not keep the trace and span ids")]
    NoIds,
}

const SEVERITY_NUMBER: &str = "severity_number";
const SEVERITY_TEXT: &str = "severity_text";

/// A position set a part resolves for the combination.
#[derive(Debug, Clone, PartialEq)]
enum Primitive {
    Values {
        field: String,
        matcher: sfst::PlanMatcher,
    },
    Presence {
        field: String,
    },
    FieldsIn {
        exact: Vec<String>,
        prefixes: Vec<String>,
        matcher: sfst::PlanMatcher,
    },
    TraceIds(Vec<sfst::TraceId>),
    SpanIds(Vec<sfst::SpanId>),
    /// The level classes of `severity_number` or `severity_text`: one set per
    /// level, then the field's presence.
    LevelClasses {
        field: &'static str,
    },
}

/// Which primitives one condition combines, by index.
#[derive(Debug, Clone, Copy)]
enum Uses {
    Field {
        values: Option<usize>,
        presence: Option<usize>,
    },
    One(usize),
    Level {
        number: usize,
        text: usize,
    },
}

/// The primitives of a plan, each once, and what every condition uses.
struct Lowered {
    primitives: Vec<Primitive>,
    conditions: Vec<Uses>,
    text: Option<usize>,
}

impl Lowered {
    fn new(plan: &FilterPlan) -> Lowered {
        let mut lowered = Lowered {
            primitives: Vec::new(),
            conditions: Vec::with_capacity(plan.conditions.len()),
            text: None,
        };
        for condition in &plan.conditions {
            let uses = match &condition.target {
                Target::Field {
                    field,
                    matcher,
                    missing,
                    ..
                } => {
                    let values = matcher.as_ref().map(|matcher| {
                        lowered.add(Primitive::Values {
                            field: field.clone(),
                            matcher: matcher.clone(),
                        })
                    });
                    let presence = missing.then(|| {
                        lowered.add(Primitive::Presence {
                            field: field.clone(),
                        })
                    });
                    Uses::Field { values, presence }
                }
                Target::TraceIds(ids) => Uses::One(lowered.add(Primitive::TraceIds(ids.clone()))),
                Target::SpanIds(ids) => Uses::One(lowered.add(Primitive::SpanIds(ids.clone()))),
                Target::Level { .. } => Uses::Level {
                    number: lowered.add(Primitive::LevelClasses {
                        field: SEVERITY_NUMBER,
                    }),
                    text: lowered.add(Primitive::LevelClasses {
                        field: SEVERITY_TEXT,
                    }),
                },
            };
            lowered.conditions.push(uses);
        }
        if let Some(PlannedText {
            exact,
            prefixes,
            matcher,
        }) = &plan.text
        {
            lowered.text = Some(lowered.add(Primitive::FieldsIn {
                exact: exact.clone(),
                prefixes: prefixes.clone(),
                matcher: matcher.clone(),
            }));
        }
        lowered
    }

    fn add(&mut self, primitive: Primitive) -> usize {
        for (i, existing) in self.primitives.iter().enumerate() {
            if *existing == primitive {
                return i;
            }
        }
        self.primitives.push(primitive);
        self.primitives.len() - 1
    }
}

impl FilterPlan {
    /// Evaluate over an indexed part: a sealed file or an indexed chunk.
    pub fn evaluate_indexed(
        &self,
        reader: &sfst::IndexReader<'_>,
    ) -> Result<PartMatch, FilterEvalError> {
        let total = reader.summary().record_count;
        let (lo, hi) = reader.range_positions(self.window_ns())?;
        let scope = sfst::PositionSet::range(lo, hi, total);
        let lowered = Lowered::new(self);

        let mut answered = Vec::with_capacity(self.conditions.len());
        for uses in &lowered.conditions {
            answered.push(indexed_answer(reader, uses, &lowered.primitives));
        }
        let text_answered = lowered
            .text
            .map(|i| indexed_primitive_answer(reader, &lowered.primitives[i]));

        // Nothing of the window is in this part: no primitive is resolved.
        let sets = if lo >= hi {
            let mut sets = Vec::with_capacity(lowered.primitives.len());
            for primitive in &lowered.primitives {
                let count = match primitive {
                    Primitive::LevelClasses { .. } => Level::ALL.len() + 1,
                    _ => 1,
                };
                sets.push(vec![sfst::PositionSet::empty(total); count]);
            }
            sets
        } else {
            resolve_indexed(reader, &lowered.primitives, (lo, hi))?
        };
        Ok(combine(
            self,
            &lowered,
            scope,
            &sets,
            &answered,
            text_answered,
        ))
    }

    /// Evaluate over a WAL tail scan. Conditions on `trace_id` or `span_id`
    /// need a scan that kept the ids.
    pub fn evaluate_tail(&self, scan: &WalScan) -> Result<PartMatch, FilterEvalError> {
        let scope = tail_scope(scan, &self.window_ns());
        let universe = scope.universe();
        let lowered = Lowered::new(self);
        let sets = resolve_tail(scan, &lowered.primitives, universe)?;
        let answered = vec![Answered::Rows; self.conditions.len()];
        let text_answered = lowered.text.map(|_| Answered::Rows);
        Ok(combine(
            self,
            &lowered,
            scope,
            &sets,
            &answered,
            text_answered,
        ))
    }
}

/// The rows of a tail scan whose time is in `window_ns`.
fn tail_scope(scan: &WalScan, window_ns: &Range<i64>) -> sfst::PositionSet {
    let rows = scan.num_rows();
    let universe = u32::try_from(rows).expect("a tail holds under 2^32 rows");
    let mut in_window = Vec::new();
    for position in 0..rows {
        if window_ns.contains(&scan.time_of_row(position)) {
            in_window.push(position as u32);
        }
    }
    sfst::PositionSet::from_sorted(in_window, universe)
}

/// How an indexed part answers one condition: by rows when one of its
/// primitives reads rows.
fn indexed_answer(
    reader: &sfst::IndexReader<'_>,
    uses: &Uses,
    primitives: &[Primitive],
) -> Answered {
    let mut used = Vec::new();
    match *uses {
        Uses::Field { values, presence } => {
            used.extend(values);
            used.extend(presence);
        }
        Uses::One(i) => used.push(i),
        Uses::Level { number, text } => {
            used.push(number);
            used.push(text);
        }
    }
    for i in used {
        if indexed_primitive_answer(reader, &primitives[i]) == Answered::Rows {
            return Answered::Rows;
        }
    }
    Answered::Index
}

fn is_high(reader: &sfst::IndexReader<'_>, field: &str) -> bool {
    reader
        .field_table()
        .get(field)
        .is_some_and(|f| f.is_high_card())
}

fn is_exact_only(matcher: &sfst::PlanMatcher) -> bool {
    matches!(matcher, sfst::PlanMatcher::Tokens { patterns, .. } if patterns.is_empty())
}

/// Mirrors how the trace plan resolves a field of high class: listed exact
/// values by lookup, everything else (and presence) by a walk of its values
/// and a read of the row blocks they are in.
fn indexed_primitive_answer(reader: &sfst::IndexReader<'_>, primitive: &Primitive) -> Answered {
    let rows = match primitive {
        Primitive::Values { field, matcher } => is_high(reader, field) && !is_exact_only(matcher),
        Primitive::Presence { field } => is_high(reader, field),
        Primitive::LevelClasses { field } => is_high(reader, field),
        Primitive::FieldsIn {
            exact,
            prefixes,
            matcher,
        } => {
            let mut rows = false;
            if !is_exact_only(matcher) {
                for entry in reader.field_table().iter() {
                    if entry.is_high_card() && in_scope(exact, prefixes, &entry.name) {
                        rows = true;
                        break;
                    }
                }
            }
            rows
        }
        Primitive::TraceIds(_) | Primitive::SpanIds(_) => true,
    };
    if rows {
        Answered::Rows
    } else {
        Answered::Index
    }
}

fn in_scope(exact: &[String], prefixes: &[String], field: &str) -> bool {
    exact.iter().any(|e| e == field) || prefixes.iter().any(|p| field.starts_with(p.as_str()))
}

/// The level class of one stored value of `field` (see [`Level`]).
fn level_class(field: &str, value: &[u8]) -> Option<usize> {
    let value = std::str::from_utf8(value).ok()?;
    let level = if field == SEVERITY_NUMBER {
        level_of_number(value)
    } else {
        level_of_text(value)
    };
    level.map(Level::index)
}

/// Resolve every primitive over an indexed part, within `[lo, hi)`.
fn resolve_indexed(
    reader: &sfst::IndexReader<'_>,
    primitives: &[Primitive],
    range: (u32, u32),
) -> Result<Vec<Vec<sfst::PositionSet>>, FilterEvalError> {
    // The trace plan's primitives compile together, so that their row-block
    // reads share one pass; `None` marks the others.
    let mut plans = Vec::new();
    let mut plan_of = Vec::with_capacity(primitives.len());
    for primitive in primitives {
        let term = match primitive {
            Primitive::Values { field, matcher } => Some(sfst::PlanTerm::Fields {
                fields: vec![field.clone()],
                matcher: matcher.clone(),
                negated: false,
            }),
            // The trace plan's negation is `presence \ match`: with nothing
            // to match it is the presence.
            Primitive::Presence { field } => Some(sfst::PlanTerm::Fields {
                fields: vec![field.clone()],
                matcher: sfst::PlanMatcher::Tokens {
                    exact: Vec::new(),
                    patterns: Vec::new(),
                },
                negated: true,
            }),
            Primitive::FieldsIn {
                exact,
                prefixes,
                matcher,
            } => Some(sfst::PlanTerm::FieldsIn {
                exact: exact.clone(),
                prefixes: prefixes.clone(),
                matcher: matcher.clone(),
            }),
            Primitive::SpanIds(ids) => Some(sfst::PlanTerm::IdColumn {
                column: sfst::IdColumnKind::SpanId,
                ids: ids.clone(),
                negated: false,
            }),
            Primitive::TraceIds(_) | Primitive::LevelClasses { .. } => None,
        };
        plan_of.push(term.map(|term| {
            plans.push(sfst::TracePlan { terms: vec![term] });
            plans.len() - 1
        }));
    }

    // The logs filter has no ceiling: a condition is answered whole or the
    // part fails.
    let limits = sfst::ScanLimits {
        rows: u64::MAX,
        dict_bytes: u64::MAX,
    };
    let mut work = sfst::ScanWork::default();
    let compiled = reader
        .compile_trace_plans(&plans, range, limits, &mut work)?
        .expect("a compilation without ceilings always completes");
    let mut compiled: Vec<Option<sfst::CompiledTracePlan>> =
        compiled.into_iter().map(Some).collect();

    let mut sets = Vec::with_capacity(primitives.len());
    for (primitive, plan) in primitives.iter().zip(plan_of) {
        let resolved = match (primitive, plan) {
            (_, Some(i)) => {
                let plan = compiled[i].take().expect("each plan is used once");
                vec![plan.into_positions()]
            }
            (Primitive::TraceIds(ids), None) => {
                vec![reader.compile_trace_ids(ids, range)?.into_positions()]
            }
            (Primitive::LevelClasses { field }, None) => level_classes_indexed(reader, field)?,
            _ => unreachable!("every other primitive is a trace plan"),
        };
        sets.push(resolved);
    }
    Ok(sets)
}

/// A dense set of a tail scan's pair tokens.
struct Tokens(Vec<u64>);

impl Tokens {
    fn new(scan: &WalScan) -> Tokens {
        Tokens(vec![0; scan.num_pairs().div_ceil(64)])
    }

    fn insert(&mut self, token: u32) {
        self.0[(token / 64) as usize] |= 1 << (token % 64);
    }

    fn contains(&self, token: u32) -> bool {
        (self.0[(token / 64) as usize] >> (token % 64)) & 1 == 1
    }
}

/// The rows of a tail holding any of `tokens`.
fn rows_with(scan: &WalScan, tokens: &Tokens, universe: u32) -> sfst::PositionSet {
    let mut positions = Vec::new();
    for position in 0..scan.num_rows() {
        let mut hit = false;
        for &token in scan.tokens_of_row(position) {
            if tokens.contains(token) {
                hit = true;
                break;
            }
        }
        if hit {
            positions.push(position as u32);
        }
    }
    sfst::PositionSet::from_sorted(positions, universe)
}

/// Resolve every primitive over a tail by its rows.
fn resolve_tail(
    scan: &WalScan,
    primitives: &[Primitive],
    universe: u32,
) -> Result<Vec<Vec<sfst::PositionSet>>, FilterEvalError> {
    let mut sets = Vec::with_capacity(primitives.len());
    for primitive in primitives {
        let resolved = match primitive {
            Primitive::Values { field, matcher } => {
                let test = sfst::PlanValueTest::new(matcher)?;
                let mut tokens = Tokens::new(scan);
                for &token in scan.tokens_of_field(field) {
                    if test.hits(scan.pair(token).1.as_bytes()) {
                        tokens.insert(token);
                    }
                }
                vec![rows_with(scan, &tokens, universe)]
            }
            Primitive::Presence { field } => {
                let mut tokens = Tokens::new(scan);
                for &token in scan.tokens_of_field(field) {
                    tokens.insert(token);
                }
                vec![rows_with(scan, &tokens, universe)]
            }
            Primitive::FieldsIn {
                exact,
                prefixes,
                matcher,
            } => {
                let test = sfst::PlanValueTest::new(matcher)?;
                let mut tokens = Tokens::new(scan);
                for token in 0..scan.num_pairs() as u32 {
                    let (field, value) = scan.pair(token);
                    if in_scope(exact, prefixes, field) && test.hits(value.as_bytes()) {
                        tokens.insert(token);
                    }
                }
                vec![rows_with(scan, &tokens, universe)]
            }
            Primitive::TraceIds(ids) => {
                let mut positions = Vec::new();
                for position in 0..universe {
                    let (trace_id, _) = scan.row_ids(position).ok_or(FilterEvalError::NoIds)?;
                    if !trace_id.is_unset() && ids.contains(&trace_id) {
                        positions.push(position);
                    }
                }
                vec![sfst::PositionSet::from_sorted(positions, universe)]
            }
            Primitive::SpanIds(ids) => {
                let mut positions = Vec::new();
                for position in 0..universe {
                    let (_, span_id) = scan.row_ids(position).ok_or(FilterEvalError::NoIds)?;
                    if !span_id.is_unset() && ids.contains(&span_id) {
                        positions.push(position);
                    }
                }
                vec![sfst::PositionSet::from_sorted(positions, universe)]
            }
            Primitive::LevelClasses { field } => {
                let classes = Level::ALL.len();
                // Per class, then the presence.
                let mut tokens: Vec<Tokens> = (0..=classes).map(|_| Tokens::new(scan)).collect();
                for &token in scan.tokens_of_field(field) {
                    if let Some(class) = level_class(field, scan.pair(token).1.as_bytes()) {
                        tokens[class].insert(token);
                    }
                    tokens[classes].insert(token);
                }
                let mut sets = Vec::with_capacity(tokens.len());
                for class_tokens in &tokens {
                    sets.push(rows_with(scan, class_tokens, universe));
                }
                sets
            }
        };
        sets.push(resolved);
    }
    Ok(sets)
}

/// Combine the primitive sets of a part into each condition's set: the one
/// place that gives `null`, `not_in` and `level` their meaning.
fn combine(
    plan: &FilterPlan,
    lowered: &Lowered,
    scope: sfst::PositionSet,
    sets: &[Vec<sfst::PositionSet>],
    answered: &[Answered],
    text_answered: Option<Answered>,
) -> PartMatch {
    let universe = scope.universe();
    let mut conditions = Vec::with_capacity(plan.conditions.len());
    for ((condition, uses), answered) in plan
        .conditions
        .iter()
        .zip(&lowered.conditions)
        .zip(answered)
    {
        let mut positions = match (&condition.target, *uses) {
            (
                Target::Field {
                    missing, negated, ..
                },
                Uses::Field { values, presence },
            ) => {
                // A record matches when a value of it is selected, or, with
                // `null` listed, when it has no value at all.
                let mut base = match values {
                    Some(i) => sets[i][0].clone(),
                    None => sfst::PositionSet::empty(universe),
                };
                if *missing {
                    let presence = presence.expect("`null` lowers to the presence");
                    let mut absent = scope.clone();
                    absent.and_not_assign(&sets[presence][0]);
                    base.or_assign(&absent);
                }
                base.and_assign(&scope);
                // The plain negation: a record without the key matches
                // `not_in` unless `null` is listed.
                if *negated {
                    complement(&scope, &base)
                } else {
                    base
                }
            }
            (Target::TraceIds(_) | Target::SpanIds(_), Uses::One(i)) => sets[i][0].clone(),
            (Target::Level { levels, negated }, Uses::Level { number, text }) => {
                let base = level_positions(&scope, *levels, &sets[number], &sets[text]);
                if *negated {
                    complement(&scope, &base)
                } else {
                    base
                }
            }
            _ => unreachable!("a condition's uses follow its target"),
        };
        positions.and_assign(&scope);
        conditions.push(ConditionMatch {
            key: condition.key.clone(),
            positions,
            answered: *answered,
        });
    }

    let text = match (lowered.text, text_answered) {
        (Some(i), Some(answered)) => {
            let mut positions = sets[i][0].clone();
            positions.and_assign(&scope);
            Some(ConditionMatch {
                key: String::new(),
                positions,
                answered,
            })
        }
        _ => None,
    };

    PartMatch {
        scope,
        conditions,
        text,
    }
}

/// How many values `level` takes: the six levels, `unknown`, then null, in
/// the order [`level_sets_indexed`] and [`level_sets_tail`] give their sets.
const LEVEL_VALUES: usize = Level::ALL.len() + 2;

/// The name of value `i` of `level` (see [`LEVEL_VALUES`]); `None` for null.
pub(in crate::logs) fn level_value_name(i: usize) -> Option<&'static str> {
    match i {
        i if i < Level::ALL.len() => Some(Level::ALL[i].name()),
        i if i == Level::ALL.len() => Some("unknown"),
        _ => None,
    }
}

/// Per value of `level`, the positions of `scope` that have it, in an
/// indexed part. A record has one level unless it holds several severity
/// values (ingest writes one), in which case it is in the set of each.
pub(in crate::logs) fn level_sets_indexed(
    reader: &sfst::IndexReader<'_>,
    scope: &sfst::PositionSet,
) -> Result<Vec<sfst::PositionSet>, FilterEvalError> {
    let mut classes = Vec::with_capacity(2);
    for field in [SEVERITY_NUMBER, SEVERITY_TEXT] {
        classes.push(level_classes_indexed(reader, field)?);
    }
    Ok(level_sets(scope, &classes[0], &classes[1]))
}

/// The positions of an indexed part per level class of the severity
/// `field`, then those that have the field at all.
fn level_classes_indexed(
    reader: &sfst::IndexReader<'_>,
    field: &str,
) -> Result<Vec<sfst::PositionSet>, sfst::Error> {
    let mut classify = |value: &[u8]| level_class(field, value);
    let found = reader.classify_values(field, Level::ALL.len(), &mut classify)?;
    let mut sets = found.classes;
    sets.push(found.presence);
    Ok(sets)
}

/// [`level_sets_indexed`] for a tail scan.
pub(in crate::logs) fn level_sets_tail(
    scan: &WalScan,
    scope: &sfst::PositionSet,
) -> Result<Vec<sfst::PositionSet>, FilterEvalError> {
    let primitives = [
        Primitive::LevelClasses {
            field: SEVERITY_NUMBER,
        },
        Primitive::LevelClasses {
            field: SEVERITY_TEXT,
        },
    ];
    let sets = resolve_tail(scan, &primitives, scope.universe())?;
    Ok(level_sets(scope, &sets[0], &sets[1]))
}

/// Per value of `level`, its positions in `scope`, from the level classes of
/// the two severity fields (each followed by its presence).
fn level_sets(
    scope: &sfst::PositionSet,
    number: &[sfst::PositionSet],
    text: &[sfst::PositionSet],
) -> Vec<sfst::PositionSet> {
    let mut sets = Vec::with_capacity(LEVEL_VALUES);
    for level in Level::ALL {
        let mut one = LevelSet::default();
        one.insert_level(level);
        sets.push(level_positions(scope, one, number, text));
    }
    let mut unknown = LevelSet::default();
    unknown.insert_unknown();
    sets.push(level_positions(scope, unknown, number, text));
    let mut null = LevelSet::default();
    null.insert_null();
    sets.push(level_positions(scope, null, number, text));
    sets
}

fn complement(scope: &sfst::PositionSet, set: &sfst::PositionSet) -> sfst::PositionSet {
    let mut out = scope.clone();
    out.and_not_assign(set);
    out
}

/// The positions of the window whose level is in `levels`. A level comes from
/// `severity_number` when it is 1 to 24, else from `severity_text` by the
/// table; a record with either field but no recognised value is `unknown`,
/// one with neither is null. `number` and `text` are the level classes of the
/// two fields, each followed by its presence.
fn level_positions(
    scope: &sfst::PositionSet,
    levels: LevelSet,
    number: &[sfst::PositionSet],
    text: &[sfst::PositionSet],
) -> sfst::PositionSet {
    let universe = scope.universe();
    let count = Level::ALL.len();
    let mut number_valid = sfst::PositionSet::empty(universe);
    let mut text_valid = sfst::PositionSet::empty(universe);
    for class in 0..count {
        number_valid.or_assign(&number[class]);
        text_valid.or_assign(&text[class]);
    }
    let mut out = sfst::PositionSet::empty(universe);
    for level in Level::ALL {
        if levels.has_level(level) {
            let mut from_text = text[level.index()].clone();
            from_text.and_not_assign(&number_valid);
            out.or_assign(&number[level.index()]);
            out.or_assign(&from_text);
        }
    }
    let mut sent = number[count].clone();
    sent.or_assign(&text[count]);
    if levels.has_unknown() {
        let mut unknown = sent.clone();
        unknown.and_not_assign(&number_valid);
        unknown.and_not_assign(&text_valid);
        out.or_assign(&unknown);
    }
    if levels.has_null() {
        out.or_assign(&complement(scope, &sent));
    }
    out.and_assign(scope);
    out
}
