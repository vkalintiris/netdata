// SPDX-License-Identifier: GPL-3.0-or-later
//! Runs the Rust code on what the C engine has read, as recorded in a trace of `-W health-trace`, and compares the answers.

mod replay;

use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, BufRead as _, BufReader};
use std::path::Path;

use serde_json::{Value, json};

use crate::definition::{Definition, read_file};
use crate::expression::{Expression, Workspace};
use crate::rule::Repeat;
use replay::Replay;

/// What a trace has shown.
#[derive(Debug, Default)]
pub struct Report {
    /// How many answers were compared.
    pub compared: usize,
    pub differences: Vec<String>,
}

/// Reads the trace as it goes, for one of all stock alerts has millions of records. Panics if it is not a trace: it is
/// written by our own driver.
pub fn check(trace: &Path) -> io::Result<Report> {
    // They do not change in a run, and are written after the first files.
    let settings = records(trace)?
        .find(|record| record["r"] == "settings")
        .expect("settings");

    let mut report = Report::default();
    let mut file = None;
    let mut replay = Replay::new(settings.clone());
    let mut is_same = true;
    for (line, record) in records(trace)?.enumerate() {
        let line = line + 1;
        match record["r"].as_str().expect("the kind of a record") {
            "expression" => {
                report.compared += 1;
                for (key, ours) in expression(&record) {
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
                let contents = AlertFile::read(&record, &settings);
                replay.add_definitions(contents.definitions.as_slice());
                if let Some(file) = file.replace(contents) {
                    file.finish(&mut report);
                }
            }
            "problem" | "rejected" | "config" => file
                .as_mut()
                .expect("a rule comes from a file")
                .compare(line, &record, &mut report),
            _ => is_same = is_same && replay.play(line, record),
        }
    }
    if let Some(file) = file {
        file.finish(&mut report);
    }
    let replayed = replay.into_report();
    report.compared += replayed.compared;
    report.differences.extend(replayed.differences);
    Ok(report)
}

fn records(trace: &Path) -> io::Result<impl Iterator<Item = Value>> {
    let lines = BufReader::new(File::open(trace)?).lines();
    Ok(lines.map(|line| {
        let line = line.expect("a trace is a text");
        serde_json::from_str(&line).expect("a line of a trace is JSON")
    }))
}

/// What Rust has read from an alert file, and C has not reported yet.
struct AlertFile {
    name: String,
    problems: std::vec::IntoIter<Vec<u8>>,
    definitions: std::vec::IntoIter<Definition>,
}

impl AlertFile {
    fn read(record: &Value, settings: &Value) -> Self {
        let name = record["name"].as_str().expect("the name of a file");
        let text = record["text"].as_str().expect("the text of a file");
        let seconds = |key: &str| {
            let seconds = settings[key].as_u64().expect("a setting");
            u32::try_from(seconds).expect("a setting")
        };
        let repeat = Repeat {
            warning: seconds("repeat_warning"),
            critical: seconds("repeat_critical"),
        };
        let contents = read_file(&bytes(text), name.as_bytes(), repeat);
        Self {
            name: name.to_owned(),
            problems: contents.problems.into_iter(),
            definitions: contents.definitions.into_iter(),
        }
    }

    fn compare(&mut self, line: usize, record: &Value, report: &mut Report) {
        report.compared += 1;
        let ours = if record["r"] == "problem" {
            self.problems
                .next()
                .map(|problem| json!({"text": text(&problem)}))
        } else {
            self.definitions.next().map(|ours| match ours.validate() {
                Ok(()) => json!({
                    "r": "config",
                    "line": ours.line,
                    "hash": text(&uuid(ours.hash())),
                    "text": text(&ours.json()),
                    "options": ours.lookup.options.0,
                    "operand": double(ours.lookup.operand),
                    "multiplier": ours.rule.delay.multiplier,
                }),
                Err(why) => json!({
                    "r": "rejected",
                    "line": ours.line,
                    "name": text(&ours.rule.name),
                    "why": why,
                }),
            })
        };

        let Some(ours) = ours else {
            report
                .differences
                .push(format!("line {line}: {}: only in C: {record}", self.name));
            return;
        };
        for (key, ours) in ours.as_object().expect("an object") {
            if !same(&record[key], ours) {
                report.differences.push(format!(
                    "line {line}: {}: {key}:\n     C {}\n  Rust {ours}",
                    self.name, record[key]
                ));
            }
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
        for definition in self.definitions {
            report.differences.push(format!(
                "{}: only in Rust: the rule of line {}",
                self.name, definition.line
            ));
        }
    }
}

/// The driver writes a byte B that is no UTF-8 as the character U+F700 + B, and so each byte of the characters U+F780 to
/// U+F7FF.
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

/// A text for [`same`], whatever its bytes are.
fn text(bytes: &[u8]) -> Value {
    let character = |byte: &u8| match byte {
        0..0x80 => char::from(*byte),
        _ => char::from_u32(0xf700 + u32::from(*byte)).expect("a character"),
    };
    bytes.iter().map(character).collect::<String>().into()
}

/// Numbers are the same if their bits are, texts if their bytes are.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => {
            a.as_f64().map(f64::to_bits) == b.as_f64().map(f64::to_bits)
        }
        (Value::String(a), Value::String(b)) => bytes(a) == bytes(b),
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

/// The inverse of [`number`].
fn double(number: f64) -> Value {
    if number.is_nan() {
        "nan".into()
    } else if number.is_infinite() {
        if number > 0.0 { "inf" } else { "-inf" }.into()
    } else {
        number.into()
    }
}

fn expression(record: &Value) -> Vec<(&'static str, Value)> {
    let source = bytes(record["text"].as_str().expect("the text of an expression"));
    let (mut expression, printed) = match Expression::parse_and_print(&source) {
        Ok(parsed) => parsed,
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
        ("printed", text(&printed)),
        ("v", result.map_or(Value::Null, double)),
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
            let report = super::check(&trace).unwrap();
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
