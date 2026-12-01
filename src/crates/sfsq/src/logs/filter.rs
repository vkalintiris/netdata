//! The filter of the new logs operations: a query model ([`LogsFilter`]),
//! its validation into a [`FilterPlan`], and the plan's evaluation over one
//! part of the data at a time (a sealed file, an indexed chunk of a WAL, a
//! WAL tail) into the matches of each condition ([`PartMatch`]).
//!
//! Beside the existing filter of [`run`](super::run), which it does not
//! change. The meaning of every operator is the one the design gives the
//! query (`in`, `not_in` and `null`, `contains`, `regex`, numeric
//! comparisons, free text over values, `trace_id`, `span_id` and the derived
//! `level`); the index and the row scan of a tail share the value comparator
//! and the combination of sets, so they cannot disagree on it.

mod evaluate;
mod level;
mod model;

pub use evaluate::{Answered, ConditionMatch, FilterEvalError, PartMatch};
pub(in crate::logs) use evaluate::{level_sets_indexed, level_sets_tail, level_value_name};
pub use level::{Level, level_of_number, level_of_text};
pub use model::{
    At, Condition, FilterError, FilterErrorCode, FilterPlan, KeyKind, LogsFilter, Operator, Text,
    TextMatch, TextScope, key_kind,
};

#[cfg(test)]
mod tests;
