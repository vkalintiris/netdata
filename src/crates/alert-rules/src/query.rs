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
        Ok(Self {
            text: text.into(),
            compiled: Arc::new(compiled),
        })
    }

    /// For a guard, whose rows say by 0 that it is false. `x > 5` has no row when x is 3 and when there is no x, and only the
    /// first says that the guard is false. So this asks for `x > bool 5`, which has a row of 0 for the first.
    pub fn condition(text: &str, options: EngineOptions) -> Result<Self, String> {
        let mut query = Self::new(text, options)?;
        if let Some(comparison) = query.compiled.outermost_comparison()
            && !comparison.returns_bool
        {
            let (left, right) = text.split_at(comparison.after_operator);
            query = Self::new(&format!("{left} bool {}", right.trim_start()), options)?;
        }
        match query.drops_rows() {
            false => Ok(query),
            true => Err(
                "a part of when has no row while it is false, which reads as missing data. Write (a > bool 5) * (b > bool 5) when \
                 both must hold, and + when one is enough"
                    .into(),
            ),
        }
    }

    /// Whether rows can be missing because of their values, not only because of missing data.
    pub fn drops_rows(&self) -> bool {
        self.compiled.drops_rows()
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

    /// The selectors that the text reads, each as a query of its own, without a range and an offset.
    pub fn selector_texts(&self) -> Vec<String> {
        let text = |bytes: &[u8]| {
            String::from_utf8_lossy(bytes)
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('\n', "\\n")
        };
        let selectors = self.compiled.selectors().map(|selector| {
            let matchers: Vec<_> = selector
                .map(|matcher| {
                    let operator = match matcher.kind() {
                        MatchType::Equal => "=",
                        MatchType::NotEqual => "!=",
                        MatchType::Regex => "=~",
                        MatchType::NotRegex => "!~",
                    };
                    format!(
                        "\"{}\"{operator}\"{}\"",
                        text(matcher.name()),
                        text(matcher.value())
                    )
                })
                .collect();
            format!("{{{}}}", matchers.join(","))
        });
        selectors.collect()
    }

    /// A single number is a row without labels, as in Prometheus. `control` can end it early, with an error.
    pub fn rows(
        &self,
        provider: &impl Provider,
        time_ms: i64,
        control: &Control,
    ) -> Result<Vec<Row>, String> {
        let time = QueryTime::Instant(Timestamp::from_unix_milliseconds(time_ms));
        let answer = self.compiled.evaluate(provider, time, control);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_selector_is_a_query_of_its_own() {
        let options = EngineOptions::default();
        let text = r#"rate(disk_io{mount_point="/a\"b", x!~"c\\d"}[5m] offset 1h) / ignoring(x) system_cpu > 5"#;
        let query = Query::new(text, options).expect("a correct query");
        let texts = query.selector_texts();
        assert_eq!(texts.len(), 2);
        for text in &texts {
            let again = Query::new(text, options).expect("a correct query");
            assert_eq!(&again.selector_texts(), std::slice::from_ref(text));
        }
        assert!(texts[0].contains(r#""mount_point"="/a\"b""#), "{texts:?}");
    }
}
