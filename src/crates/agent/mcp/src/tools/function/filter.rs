// SPDX-License-Identifier: GPL-3.0-or-later
//! The `conditions` and `q` of a call: which rows of a table are kept.

use std::cmp::Ordering;

use nd_text::PrefixMode;
use nd_text::pattern::{Separators, SimplePattern};
use serde_json::Value;

use crate::error::McpError;

pub(super) const MAX_CONDITIONS: usize = 20;
/// What separates the words of a pattern.
const SEPARATORS: &str = ",|\t\r\n\x0c\x0b";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Operator {
    Equal,
    NotEqual,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
    Match,
    NotMatch,
}

impl Operator {
    fn of(name: &str) -> Option<Self> {
        Some(match name {
            "==" => Self::Equal,
            "!=" | "<>" => Self::NotEqual,
            "<" => Self::Less,
            "<=" => Self::LessOrEqual,
            ">" => Self::Greater,
            ">=" => Self::GreaterOrEqual,
            "match" | "like" | "in" => Self::Match,
            "not match" | "not like" | "not in" => Self::NotMatch,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Equal => "==",
            Self::NotEqual => "!=",
            Self::Less => "<",
            Self::LessOrEqual => "<=",
            Self::Greater => ">",
            Self::GreaterOrEqual => ">=",
            Self::Match => "match",
            Self::NotMatch => "not match",
        }
    }

    /// Whether two things in this order satisfy it. The pattern operators never do.
    fn holds(self, order: Option<Ordering>) -> bool {
        match self {
            Self::Equal => order == Some(Ordering::Equal),
            Self::NotEqual => order != Some(Ordering::Equal),
            Self::Less => order == Some(Ordering::Less),
            Self::LessOrEqual => matches!(order, Some(Ordering::Less | Ordering::Equal)),
            Self::Greater => order == Some(Ordering::Greater),
            Self::GreaterOrEqual => matches!(order, Some(Ordering::Greater | Ordering::Equal)),
            Self::Match | Self::NotMatch => false,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Condition {
    /// `*` or empty for every column.
    pub(crate) column: String,
    pub(crate) operator: Operator,
    /// Never `null`.
    value: Value,
    pattern: Option<SimplePattern>,
}

/// A value as text: strings as they are, the rest as JSON.
pub(super) fn text_of(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn truth(value: &Value) -> bool {
    match value {
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
        Value::String(text) => !text.is_empty(),
        _ => false,
    }
}

impl Condition {
    fn new(column: String, operator: Operator, value: Value) -> Self {
        let pattern = matches!(operator, Operator::Match | Operator::NotMatch)
            .then(|| text_of(&value))
            // nothing and `*` are no pattern, and match no row
            .filter(|text| !text.is_empty() && text != "*")
            .map(|text| {
                SimplePattern::new(
                    text,
                    Separators::Set(SEPARATORS),
                    PrefixMode::Substring,
                    false,
                )
            });
        Self {
            column,
            operator,
            value,
            pattern,
        }
    }

    /// What `q` asks: any column contains it.
    pub fn full_text(query: &str) -> Self {
        Self::new("*".into(), Operator::Match, query.into())
    }

    pub fn every_column(&self) -> bool {
        self.column.is_empty() || self.column == "*"
    }

    /// The text of a `match` with a wildcard in it, which a history function cannot use.
    pub fn wildcards(&self) -> Option<&str> {
        self.value
            .as_str()
            .filter(|_| self.operator == Operator::Match && self.pattern.is_some())
            .filter(|text| text.contains(['*', '?']))
    }

    pub fn matches(&self, value: &Value) -> bool {
        // a cell without a value meets no condition, not even `!=`
        if value.is_null() {
            return false;
        }
        if matches!(self.operator, Operator::Match | Operator::NotMatch) {
            return self.pattern.as_ref().is_some_and(|pattern| {
                pattern.matches(text_of(value)) == (self.operator == Operator::Match)
            });
        }
        match &self.value {
            Value::Number(wanted) => {
                let number = match value {
                    Value::Number(n) => n.as_f64(),
                    Value::String(text) => match text.trim_start().parse::<f64>() {
                        Ok(number) => Some(number),
                        // a text that is no number is compared as text, with nothing
                        Err(_) => return self.operator.holds(Some(text.as_str().cmp(""))),
                    },
                    _ => return self.operator == Operator::NotEqual,
                };
                let order = number
                    .zip(wanted.as_f64())
                    .and_then(|(a, b)| a.partial_cmp(&b));
                self.operator.holds(order)
            }
            Value::Bool(wanted) => match self.operator {
                Operator::Equal => truth(value) == *wanted,
                Operator::NotEqual => truth(value) != *wanted,
                _ => false,
            },
            wanted => self
                .operator
                .holds(Some(text_of(value).cmp(&text_of(wanted)))),
        }
    }
}

/// `[[column, operator, value], ...]`.
pub(super) fn parse(conditions: &[Value]) -> Result<Vec<Condition>, McpError> {
    if conditions.len() > MAX_CONDITIONS {
        return Err(McpError::invalid_params(format!(
            "Too many conditions. Maximum is {MAX_CONDITIONS}."
        )));
    }
    conditions
        .iter()
        .enumerate()
        .map(|(i, condition)| {
            let Some([column, operator, value]) = condition.as_array().map(Vec::as_slice) else {
                return Err(McpError::invalid_params(format!(
                    "Invalid condition format at index {i}. Expected [column, operator, value]"
                )));
            };
            let (Some(column), Some(operator), false) =
                (column.as_str(), operator.as_str(), value.is_null())
            else {
                return Err(McpError::invalid_params(format!(
                    "Invalid condition element types at index {i}. Expected [string, string, any]"
                )));
            };
            let Some(operator) = Operator::of(operator) else {
                return Err(McpError::invalid_params(format!(
                    "Invalid operator '{operator}' at index {i}. Valid operators are: ==, !=, <>, <, <=, >, >=, \
                     match, not match"
                )));
            };
            Ok(Condition::new(column.to_string(), operator, value.clone()))
        })
        .collect()
}
