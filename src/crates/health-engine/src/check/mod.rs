// SPDX-License-Identifier: GPL-3.0-or-later
//! Runs the Rust code on what the C engine has read, as recorded in a trace of `-W health-trace`, and compares the answers.

mod replay;

use std::fs::File;
use std::io::{self, BufRead as _, BufReader};
use std::path::Path;

use serde_json::{Value, json};

use crate::definition::{Item, read_file, uuid};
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
                replay.add_definitions(contents.items.as_slice());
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
    items: std::vec::IntoIter<Item>,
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
        Self {
            name: name.to_owned(),
            items: read_file(&bytes(text), name.as_bytes(), repeat).into_iter(),
        }
    }

    /// Rules and problems come in the same order.
    fn compare(&mut self, line: usize, record: &Value, report: &mut Report) {
        report.compared += 1;
        let ours = self.items.next().map(|item| match item {
            Item::Problem(problem) => json!({"r": "problem", "text": text(&problem)}),
            Item::Rule(ours) => match ours.validate() {
                Ok(()) => json!({
                    "r": "config",
                    "line": ours.line,
                    "hash": uuid(ours.hash()),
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
            },
        });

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
        for item in self.items {
            let ours = match item {
                Item::Problem(problem) => String::from_utf8_lossy(&problem).into_owned(),
                Item::Rule(rule) => format!("the rule of line {}", rule.line),
            };
            let difference = format!("{}: only in Rust: {ours}", self.name);
            report.differences.push(difference);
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

/// What became of an expression that belongs to no alert.
pub struct Played {
    pub source: Vec<u8>,
    pub printed: Vec<u8>,
    pub value: Option<f64>,
    pub log: Vec<u8>,
}

/// Parses and evaluates the `text` of a step of a scenario, a JSON object, with its `constants` and `values`. Without an
/// expression, returns the place where the parser stopped.
pub fn play_expression(step: &[u8]) -> Result<Played, usize> {
    play(&serde_json::from_slice(step).expect("a step is JSON"))
}

fn play(step: &Value) -> Result<Played, usize> {
    let source = bytes(step["text"].as_str().expect("the text of an expression"));
    let (mut expression, printed) =
        Expression::parse_and_print(&source).map_err(|error| error.at)?;

    for constant in step["constants"].as_array().into_iter().flatten() {
        let name = constant[0].as_str().expect("the name of a constant");
        expression.set_constant(name.as_bytes(), number(&constant[1]));
    }

    let mut workspace = Workspace::default();
    let empty = serde_json::Map::new();
    let values = step["values"].as_object().unwrap_or(&empty);
    let value = expression.evaluate(&mut workspace, |name| {
        values.get(std::str::from_utf8(name).ok()?).map(number)
    });
    Ok(Played {
        source: expression.source().to_vec(),
        printed,
        value: value.ok(),
        log: workspace.log().to_vec(),
    })
}

/// The members of the record of an expression, null if it has none.
fn expression(record: &Value) -> Vec<(&'static str, Value)> {
    match play(record) {
        Err(at) => vec![("at", at.into()), ("printed", Value::Null)],
        Ok(played) => vec![
            ("at", Value::Null),
            ("source", text(&played.source)),
            ("printed", text(&played.printed)),
            ("v", played.value.map_or(Value::Null, double)),
            ("log", text(&played.log)),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeSet, fs, path::PathBuf};

    fn traces() -> Vec<PathBuf> {
        let scenarios =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/health-engine/scenarios");
        let directories = fs::read_dir(scenarios).expect("the scenarios");
        directories
            .map(|directory| directory.expect("a directory").path().join("trace.jsonl"))
            .collect()
    }

    #[test]
    fn stored_traces() {
        for trace in traces() {
            let report = check(&trace).expect("a trace");
            let name = trace.display();
            assert!(report.compared > 0, "{name}");
            assert_eq!(report.differences, [""; 0], "{name}");
        }
    }

    /// Whether the check finds a difference. A panic is one too: the trace is not one of our driver.
    fn is_refused(lines: &[String]) -> bool {
        let thread = std::thread::current().id();
        let name = format!("health-check-{}-{thread:?}.jsonl", std::process::id());
        let path = std::env::temp_dir().join(name);
        fs::write(&path, lines.join("\n")).expect("a file");
        let report = std::panic::catch_unwind(|| check(&path).expect("a file"));
        fs::remove_file(&path).expect("the file");
        report.map_or(true, |report| !report.differences.is_empty())
    }

    fn lines(trace: &Path) -> Vec<String> {
        let text = fs::read_to_string(trace).expect("a trace");
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn a_trace_that_is_cut_off_is_refused() {
        for trace in traces() {
            let lines = lines(&trace);
            // In the log at the end, in the middle, and only without the last record.
            for left in [lines.len() * 2 / 3, lines.len() - 2, lines.len() - 1] {
                assert!(is_refused(&lines[..left]), "{}: {left}", trace.display());
            }
        }
    }

    #[test]
    fn an_entry_of_the_log_that_is_too_much_or_missing_is_refused() {
        let mut tried = 0;
        for trace in traces() {
            let lines = lines(&trace);
            let is_saved = |line: &&String| line.starts_with(r#"{"r":"saved""#);
            let Some(last) = lines.iter().rposition(|line| is_saved(&line)) else {
                continue;
            };
            let (mut more, mut less) = (lines.clone(), lines.clone());
            more.insert(last, lines[last].clone());
            less.remove(last);
            assert!(
                is_refused(&more) && is_refused(&less),
                "{}",
                trace.display()
            );
            tried += 1;
        }
        assert!(tried > 5);
    }

    #[test]
    fn each_member_that_is_changed_makes_a_difference() {
        /// The answers of C. The others are what the engine is given.
        const ANSWERS: [&str; 13] = [
            "expression",
            "problem",
            "rejected",
            "config",
            "entry",
            "eval",
            "last_notified",
            "lookup",
            "message",
            "notify",
            "saved",
            "state",
            "var",
        ];
        /// What the engine is given, and what the Agent makes of its answers. The comparison of both engines in the Agent has it.
        const NOT_DECIDED: [&str; 6] = [
            "entry.new_text",
            "entry.old_text",
            "expression.values",
            "lookup.null",
            "saved.exit_code",
            "state.transition",
        ];
        let (mut done, mut missed) = (BTreeSet::new(), BTreeSet::new());
        for trace in traces() {
            let mut lines = lines(&trace);
            for line in 0..lines.len() {
                let record: Value = serde_json::from_str(&lines[line]).expect("JSON");
                let kind = record["r"].as_str().expect("a kind").to_owned();
                if !ANSWERS.contains(&&*kind) {
                    continue;
                }
                for (key, value) in record.as_object().expect("an object") {
                    if key == "r" || !done.insert(format!("{kind}.{key}")) {
                        continue;
                    }
                    let mut changed = record.clone();
                    changed[key] = match value {
                        Value::Number(number) => match number.as_i64() {
                            Some(number) => (number + 1_000_000).into(),
                            None => (number.as_f64().expect("a number") + 1e6).into(),
                        },
                        _ => "CHANGED".into(),
                    };
                    let line_before = std::mem::replace(&mut lines[line], changed.to_string());
                    if !is_refused(&lines) {
                        missed.insert(format!("{kind}.{key}"));
                    }
                    lines[line] = line_before;
                }
            }
        }
        assert!(done.len() > 80, "{done:?}");
        assert_eq!(missed, NOT_DECIDED.map(String::from).into());
    }
}
