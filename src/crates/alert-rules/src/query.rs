// SPDX-License-Identifier: GPL-3.0-or-later
//! An expression of a rule, and the rows of its answer.
use netdata_promql_engine::{
    CompiledQuery, EngineOptions, QueryTime, Timestamp, Value,
    storage::{Control, MatchType, Provider},
};
use std::sync::Arc;

/// In the order of the names.
pub type Labels = Vec<(String, String)>;

/// One line of an answer: whom it is about, and the value.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub labels: Labels,
    pub value: f64,
}

#[derive(Clone, Debug)]
pub struct Query {
    pub text: String,
    compiled: Arc<CompiledQuery>,
    /// The rows say by 1 and 0 whether something is so. Else a row says that it is so, by being there.
    pub is_condition: bool,
}

/// The labels that tell the dimensions of a chart from each other.
pub const DIMENSION: [&str; 2] = ["netdata_dimension_id", "netdata_dimension_name"];

impl Query {
    pub fn new(text: &str, options: EngineOptions) -> Result<Self, String> {
        let compiled =
            CompiledQuery::new(text, options).map_err(|error| match error.position() {
                Some(at) => format!(
                    "line {}, column {} of the expression: {error}",
                    at.line, at.column
                ),
                None => error.to_string(),
            })?;
        let comparison = compiled.outermost_comparison();
        Ok(Self {
            text: text.into(),
            is_condition: comparison.is_some_and(|comparison| comparison.returns_bool),
            compiled: Arc::new(compiled),
        })
    }

    /// For a guard. `x > 5` has no row when x is 3 and when there is no x, and only the first says that the guard is false. So
    /// this asks for `x > bool 5`, which has a row of 0 for the first.
    pub fn condition(text: &str, options: EngineOptions) -> Result<Self, String> {
        let query = Self::new(text, options)?;
        if !query.drops_rows() {
            return Ok(query);
        }
        let comparison = query.compiled.outermost_comparison();
        let at = comparison
            .expect("a comparison drops the rows")
            .after_operator;
        Self::new(
            &format!("{} bool {}", &text[..at], text[at..].trim_start()),
            options,
        )
    }

    /// Whether the query is a comparison that has rows only for what is true.
    pub fn drops_rows(&self) -> bool {
        self.compiled.outermost_comparison().is_some() && !self.is_condition
    }

    /// Whether the text names the dimension of each series that it reads. The labels of the dimension are then the same in all
    /// rows, and say nothing about whom a row is about.
    pub fn names_dimension(&self) -> bool {
        let mut selectors = self.compiled.selectors().peekable();
        selectors.peek().is_some()
            && selectors.all(|mut selector| {
                selector.any(|matcher| {
                    DIMENSION
                        .iter()
                        .any(|name| name.as_bytes() == matcher.name())
                        && matcher.kind() == MatchType::Equal
                        && !matcher.value().is_empty()
                })
            })
    }

    /// A single number is a row without labels, as in Prometheus.
    pub fn rows(&self, provider: &impl Provider, time_ms: i64) -> Result<Vec<Row>, String> {
        let time = QueryTime::Instant(Timestamp::from_unix_milliseconds(time_ms));
        let answer = self.compiled.evaluate(provider, time, &Control::default());
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        Ok(match answer.map_err(|error| error.to_string())?.value {
            Value::Scalar(point) => vec![Row {
                labels: Labels::new(),
                value: point.value,
            }],
            Value::Vector(series) => series
                .iter()
                .map(|series| Row {
                    labels: series
                        .labels
                        .iter()
                        .map(|(name, value)| (text(name), text(value)))
                        .collect(),
                    // A histogram has no single value; Prometheus takes 0 too.
                    value: series.floats.first().map_or(0.0, |point| point.value),
                })
                .collect(),
            _ => {
                return Err(
                    "the expression gives neither a number nor one value per series".into(),
                );
            }
        })
    }
}
