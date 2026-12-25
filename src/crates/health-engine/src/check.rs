// SPDX-License-Identifier: GPL-3.0-or-later
//! Runs the Rust code on what the C engine has read, as recorded in a trace of `-W health-trace`, and compares the answers.

use std::fmt::Write as _;

use serde_json::Value;

use crate::expression::{Expression, Workspace};

/// What a trace has shown.
#[derive(Debug, Default)]
pub struct Report {
    /// How many answers were compared.
    pub compared: usize,
    pub differences: Vec<String>,
}

/// Panics if the trace is not one: it is written by our own driver.
pub fn check(trace: &str) -> Report {
    let mut report = Report::default();
    for (line, record) in trace.lines().enumerate() {
        let record: Value = serde_json::from_str(record).expect("a line of a trace is JSON");
        if record["r"] == "expression" {
            report.compared += 1;
            let ours = expression(&record);
            for (key, ours) in ours {
                let c = record.get(key).unwrap_or(&Value::Null);
                if !same(c, &ours) {
                    let mut text = String::new();
                    write!(
                        text,
                        "line {}: {}: {key}: C {c}, Rust {ours}",
                        line + 1,
                        record["text"]
                    )
                    .expect("a string takes all");
                    report.differences.push(text);
                }
            }
        }
    }
    report
}

/// Numbers are the same if their bits are.
fn same(a: &Value, b: &Value) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(a), Some(b)) => a.to_bits() == b.to_bits(),
        _ => a == b,
    }
}

fn number(value: &Value) -> f64 {
    match value.as_str() {
        Some("nan") => f64::NAN,
        Some("inf") => f64::INFINITY,
        Some("-inf") => f64::NEG_INFINITY,
        _ => value.as_f64().expect("a number of a trace"),
    }
}

fn text(bytes: &[u8]) -> Value {
    String::from_utf8_lossy(bytes).into()
}

fn expression(record: &Value) -> Vec<(&'static str, Value)> {
    let source = record["text"].as_str().expect("the text of an expression");
    let mut expression = match Expression::parse(source.as_bytes()) {
        Ok(expression) => expression,
        Err(error) => return vec![("at", error.at.into()), ("printed", Value::Null)],
    };

    let empty = serde_json::Map::new();
    for constant in record["constants"].as_array().into_iter().flatten() {
        let name = constant[0].as_str().expect("the name of a constant");
        expression.set_constant(name.as_bytes(), number(&constant[1]));
    }

    let mut workspace = Workspace::default();
    let values = record["values"].as_object().unwrap_or(&empty);
    let result = expression.evaluate(&mut workspace, |name| {
        values.get(std::str::from_utf8(name).ok()?).map(number)
    });
    vec![
        ("at", Value::Null),
        ("source", text(expression.source())),
        ("printed", text(expression.printed())),
        ("v", result.map_or(Value::Null, Value::from)),
        ("log", text(workspace.log())),
    ]
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    #[test]
    fn stored_traces() {
        let scenarios =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/health-engine/scenarios");
        let mut compared = 0;
        for directory in std::fs::read_dir(scenarios).unwrap() {
            let trace = directory.unwrap().path().join("trace.jsonl");
            let report = super::check(&std::fs::read_to_string(&trace).unwrap());
            assert!(
                report.differences.is_empty(),
                "{}: {:#?}",
                trace.display(),
                report.differences
            );
            compared += report.compared;
        }
        assert!(compared > 0);
    }
}
