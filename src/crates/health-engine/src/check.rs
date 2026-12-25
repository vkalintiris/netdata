// SPDX-License-Identifier: GPL-3.0-or-later
//! Runs the Rust code on what the C engine has read, as recorded in a trace of `-W health-trace`, and compares the answers.

use std::fmt::Write as _;

use serde_json::Value;

use crate::expression::{Expression, Workspace};
use crate::rule::{Repeat, Rule, read_file};

/// What a trace has shown.
#[derive(Debug, Default)]
pub struct Report {
    /// How many answers were compared.
    pub compared: usize,
    pub differences: Vec<String>,
}

/// Panics if the trace is not one: it is written by our own driver.
pub fn check(trace: &str) -> Report {
    let records: Vec<Value> = trace
        .lines()
        .map(|record| serde_json::from_str(record).expect("a line of a trace is JSON"))
        .collect();
    // They do not change in a run, and are written after the first files.
    let settings = records.iter().find(|record| record["r"] == "settings");

    let mut report = Report::default();
    let mut file = None;
    for (line, record) in records.iter().enumerate() {
        let line = line + 1;
        match record["r"].as_str().expect("the kind of a record") {
            "expression" => {
                report.compared += 1;
                for (key, ours) in expression(record) {
                    let c = record.get(key).unwrap_or(&Value::Null);
                    if !same(c, &ours) {
                        report.differences.push(format!(
                            "line {line}: {}: {key}: C {c}, Rust {ours}",
                            record["text"]
                        ));
                    }
                }
            }
            "file" => {
                if let Some(file) = file.replace(File::read(record, settings)) {
                    file.finish(&mut report);
                }
            }
            "problem" | "rejected" | "config" => file
                .as_mut()
                .expect("a rule comes from a file")
                .compare(line, record, &mut report),
            _ => {}
        }
    }
    if let Some(file) = file {
        file.finish(&mut report);
    }
    report
}

/// What Rust has read from an alert file, and C has not reported yet.
struct File {
    name: String,
    problems: std::vec::IntoIter<Vec<u8>>,
    rules: std::vec::IntoIter<Rule>,
}

impl File {
    fn read(record: &Value, settings: Option<&Value>) -> Self {
        let name = record["name"].as_str().expect("the name of a file");
        let text = record["text"].as_str().expect("the text of a file");
        let seconds = |key: &str| {
            let seconds = settings.and_then(|settings| settings[key].as_u64());
            seconds.map_or(0, |seconds| u32::try_from(seconds).expect("a setting"))
        };
        let repeat = Repeat {
            custom: false,
            warning: seconds("repeat_warning"),
            critical: seconds("repeat_critical"),
        };
        let contents = read_file(&bytes(text), name.as_bytes(), repeat);
        Self {
            name: name.to_owned(),
            problems: contents.problems.into_iter(),
            rules: contents.rules.into_iter(),
        }
    }

    fn compare(&mut self, line: usize, record: &Value, report: &mut Report) {
        report.compared += 1;
        let c = |key: &str| bytes(record[key].as_str().unwrap_or_default());
        let (c, ours) = if record["r"] == "problem" {
            (vec![c("text")], self.problems.next().map(|text| vec![text]))
        } else {
            let number = record["line"].to_string().into_bytes();
            let ours = self.rules.next().map(|rule| {
                let line = rule.line.to_string().into_bytes();
                match rule.validate() {
                    Ok(()) => vec![line, uuid(rule.hash()), rule.json()],
                    Err(why) => vec![line, rule.name, why.into()],
                }
            });
            let keys = if record["r"] == "config" {
                ["hash", "text"]
            } else {
                ["name", "why"]
            };
            (vec![number, c(keys[0]), c(keys[1])], ours)
        };

        if ours.as_ref() != Some(&c) {
            let show = |texts: &[Vec<u8>]| String::from_utf8_lossy(&texts.join(&b' ')).into_owned();
            report.differences.push(format!(
                "line {line}: {}:\n     C {}\n  Rust {}",
                self.name,
                show(&c),
                ours.map_or("nothing".into(), |ours| show(&ours))
            ));
        }
    }

    fn finish(self, report: &mut Report) {
        for problem in self.problems {
            report.differences.push(format!(
                "{}: only in Rust: {}",
                self.name,
                String::from_utf8_lossy(&problem)
            ));
        }
        for rule in self.rules {
            report.differences.push(format!(
                "{}: only in Rust: the rule of line {}",
                self.name, rule.line
            ));
        }
    }
}

/// The driver writes a byte B that is no UTF-8 as the character U+F700 + B.
fn bytes(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for c in text.chars() {
        match u32::from(c) {
            byte @ 0xf780..=0xf7ff => out.push(byte as u8),
            _ => out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
    out
}

fn uuid(bytes: [u8; 16]) -> Vec<u8> {
    let mut text = String::new();
    for (i, byte) in bytes.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            text.push('-');
        }
        write!(text, "{byte:02x}").expect("a string takes all");
    }
    text.into_bytes()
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
