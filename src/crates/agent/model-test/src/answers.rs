// SPDX-License-Identifier: GPL-3.0-or-later
use serde_json::Value;

/// Where our answer is not that of C, each with its path, such as `/view/units/0`.
///
/// `is_known` looks at each pair of values before this does, and accepts it with all that is in it: what belongs to the
/// machine or the moment, what differs on purpose, numbers that are [`close`]. It gets the path, the value of C and ours;
/// `null` stands for a member that one of the two does not have.
pub fn differences(
    c: &Value,
    ours: &Value,
    is_known: impl Fn(&str, &Value, &Value) -> bool,
) -> Vec<String> {
    let mut found = Vec::new();
    compare("", c, ours, &is_known, &mut found);
    found
}

fn compare(
    path: &str,
    c: &Value,
    ours: &Value,
    is_known: &dyn Fn(&str, &Value, &Value) -> bool,
    found: &mut Vec<String>,
) {
    if is_known(path, c, ours) {
        return;
    }
    match (c, ours) {
        (Value::Object(c), Value::Object(ours)) => {
            for key in c.keys().chain(ours.keys().filter(|k| !c.contains_key(*k))) {
                let path = format!("{path}/{key}");
                match (c.get(key), ours.get(key)) {
                    (Some(c), Some(ours)) => compare(&path, c, ours, is_known, found),
                    (Some(c), None) if !is_known(&path, c, &Value::Null) => {
                        found.push(format!("{path}: C {}, ours has none", short(c)));
                    }
                    (None, Some(ours)) if !is_known(&path, &Value::Null, ours) => {
                        found.push(format!("{path}: C has none, ours {}", short(ours)));
                    }
                    _ => {}
                }
            }
        }
        (Value::Array(c), Value::Array(ours)) if c.len() == ours.len() => {
            for (at, (c, ours)) in c.iter().zip(ours).enumerate() {
                compare(&format!("{path}/{at}"), c, ours, is_known, found);
            }
        }
        (Value::Array(c), Value::Array(ours)) => {
            found.push(format!("{path}: C has {}, we have {}", c.len(), ours.len()))
        }
        // 1 and 1.0 are one number in JSON
        (Value::Number(a), Value::Number(b))
            if (a.is_f64() || b.is_f64()) && a.as_f64() == b.as_f64() => {}
        _ if c == ours => {}
        _ => found.push(format!("{path}: C {}, ours {}", short(c), short(ours))),
    }
}

fn short(value: &Value) -> String {
    const MOST: usize = 200;
    let text = value.to_string();
    match text.char_indices().nth(MOST) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text,
    }
}

/// Whether two numbers are the same but for how they were written: C prints seven decimals. `absolute` allows for the
/// decimals, `relative` for the digits that the storage keeps. Two NANs are the same.
pub fn close(a: f64, b: f64, absolute: f64, relative: f64) -> bool {
    a == b
        || a.is_nan() && b.is_nan()
        || (a - b).abs() <= absolute + relative * a.abs().max(b.abs())
}

/// Recorded cases, which are all compared before the test fails for some of them.
#[derive(Debug, Default)]
pub struct Cases {
    compared: usize,
    failed: Vec<String>,
}

impl Cases {
    /// One case, and what is wrong with it.
    pub fn add(&mut self, name: &str, mut wrong: Vec<String>) {
        const SHOWN: usize = 6;
        self.compared += 1;
        if !wrong.is_empty() {
            let count = wrong.len();
            wrong.truncate(SHOWN);
            self.failed
                .push(format!("{name} ({count}):\n  {}", wrong.join("\n  ")));
        }
    }

    /// Fails for what is wrong, and when there was no case.
    #[track_caller]
    pub fn end(self) {
        assert!(self.compared > 0, "there was no case to compare");
        assert!(
            self.failed.is_empty(),
            "{} of {} cases differ:\n{}",
            self.failed.len(),
            self.compared,
            self.failed.join("\n")
        );
    }
}
