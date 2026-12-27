// SPDX-License-Identifier: GPL-3.0-or-later
//! Alert files: lines of `key: value`, where `alarm` and `template` start a rule.

use super::words::{alert_name, single_spaced, trim, words};
use super::{Definition, duration, float, lookup};
use crate::expression::Expression;
use crate::number;
use crate::rule::{Delay, Repeat, Rule};
use crate::text::is_space;

/// The buffer of C for a line. A longer line is read in pieces, as if they were lines.
const LINE_SIZE: usize = 4096;

/// What a file holds.
#[derive(Debug)]
pub enum Item {
    /// A rule, also one that [`Definition::validate`] refuses.
    Rule(Box<Definition>),
    /// A message for the log.
    Problem(Vec<u8>),
}

/// Reads the text of an alert file. A problem comes before the rule that has it. `name` is for the messages. `repeat` is for
/// rules that do not say how often to repeat.
pub fn read_file(text: &[u8], name: &[u8], repeat: Repeat) -> Vec<Item> {
    let mut reader = Reader {
        definition: None,
        green: f64::NAN,
        red: f64::NAN,
        repeat,
        problems: Problems {
            file: name,
            line: 0,
            found: Vec::new(),
        },
    };

    let mut rest = text;
    let mut buffer = Vec::with_capacity(LINE_SIZE);
    loop {
        // C asks for no characters if the buffer is full, and takes the answer for the end of the file.
        let ended = rest.is_empty() || buffer.len() == LINE_SIZE - 1;
        if rest.is_empty() && buffer.is_empty() {
            break;
        }
        append_line(&mut buffer, &mut rest);
        reader.problems.line += 1;

        let line = trim(&buffer);
        if !line.is_empty() && !line.starts_with(b"#") {
            if !ended && let Some(continued) = line.strip_suffix(b"\\") {
                let start = buffer.iter().take_while(|c| is_space(**c)).count();
                let end = start + continued.len();
                buffer.truncate(end);
                buffer.push(b' ');
                continue;
            }
            reader.line(line);
        }
        buffer.clear();
    }

    reader.finish_rule();
    reader.problems.found
}

/// Moves one line to the buffer, or the part of it that the buffer of C has room for. What follows a NUL byte is lost.
fn append_line(buffer: &mut Vec<u8>, rest: &mut &[u8]) {
    let room = (LINE_SIZE - 1 - buffer.len()).min(rest.len());
    let end = rest[..room].iter().position(|c| *c == b'\n');
    let (line, after) = rest.split_at(end.map_or(room, |end| end + 1));
    *rest = after;
    buffer.extend(line.iter().take_while(|c| **c != 0));
}

/// Takes the messages about one file.
pub(super) struct Problems<'a> {
    file: &'a [u8],
    line: usize,
    /// With the rules that are finished.
    found: Vec<Item>,
}

impl<'a> Problems<'a> {
    pub(super) fn add(&mut self, parts: &[&[u8]]) {
        self.found.push(Item::Problem(parts.concat()));
    }

    pub(super) fn place(&self) -> (Vec<u8>, &'a [u8]) {
        (self.line.to_string().into_bytes(), self.file)
    }

    /// The message starts with the place of the line.
    pub(super) fn here(&mut self, parts: &[&[u8]]) {
        let (line, file) = self.place();
        let mut text = [
            b"Health configuration at line ",
            line.as_slice(),
            b" of file '",
            file,
            b"'",
        ]
        .concat();
        text.extend(parts.concat());
        self.found.push(Item::Problem(text));
    }

    fn invalid_line(&mut self, why: &str) {
        let (line, file) = self.place();
        self.add(&[
            b"Health configuration has invalid line ",
            &line,
            b" of file '",
            file,
            b"'. ",
            why.as_bytes(),
            b" Ignoring it.",
        ]);
    }
}

struct Reader<'a> {
    /// The rule that the lines are about.
    definition: Option<Box<Definition>>,
    green: f64,
    red: f64,
    repeat: Repeat,
    problems: Problems<'a>,
}

impl Reader<'_> {
    fn line(&mut self, line: &[u8]) {
        let Some(colon) = line.iter().position(|c| *c == b':') else {
            self.problems.invalid_line("It does not contain a ':'.");
            return;
        };
        let key = single_spaced(&line[..colon]);
        let value = single_spaced(&line[colon + 1..]);
        if key.is_empty() {
            self.problems.invalid_line("Keyword is empty.");
        } else if value.is_empty() {
            self.problems.invalid_line("value is empty.");
        } else {
            self.pair(&key, value);
        }
    }

    fn pair(&mut self, key: &[u8], mut value: Vec<u8>) {
        let lower = key.to_ascii_lowercase();
        if matches!(&*lower, b"alarm" | b"template") {
            self.finish_rule();
            self.begin_rule(&value, lower == b"template");
            return;
        }

        let problems = &mut self.problems;
        let Some(definition) = &mut self.definition else {
            problems.here(&[
                b" has unknown key '",
                key,
                b"'. Expected either 'alarm' or 'template'.",
            ]);
            return;
        };

        if matches!(
            &*lower,
            b"class" | b"component" | b"type" | b"exec" | b"to" | b"units" | b"summary" | b"info"
        ) {
            for c in &mut value {
                if matches!(c, b'\'' | b'"') {
                    *c = b' ';
                }
            }
        }

        let rule = &mut definition.rule;
        match &*lower {
            b"on" => set(&mut rule.on, value, &rule.name, key, problems),
            b"class" => set(&mut definition.class, value, &rule.name, key, problems),
            b"component" => set(&mut definition.component, value, &rule.name, key, problems),
            b"type" => set(&mut definition.kind, value, &rule.name, key, problems),
            b"exec" => set(&mut definition.exec, value, &rule.name, key, problems),
            b"to" => set(&mut definition.recipient, value, &rule.name, key, problems),
            b"units" => set(&mut definition.units, value, &rule.name, key, problems),
            b"summary" => set(&mut rule.summary, value, &rule.name, key, problems),
            b"info" => set(&mut rule.info, value, &rule.name, key, problems),
            b"os" => labels(rule, "_os", &value, key, problems),
            b"hosts" => labels(rule, "_hostname", &value, key, problems),
            b"host labels" => labels(rule, "", &value, key, problems),
            b"plugin" => labels(rule, "_collect_plugin", &value, key, problems),
            b"module" => labels(rule, "_collect_module", &value, key, problems),
            b"chart labels" => labels(rule, "", &value, key, problems),
            b"lookup" => {
                if !lookup::read(&value, definition, problems) {
                    definition.rule.enabled = false;
                }
            }
            b"every" => match duration::seconds(&value) {
                Some(seconds @ 0..) => rule.every = seconds,
                _ => problems.here(&[
                    b" for alarm '",
                    &rule.name,
                    b"' at key '",
                    key,
                    b"' cannot parse duration: '",
                    &value,
                    b"'.",
                ]),
            },
            b"green" => self.green = threshold(&value, &rule.name, key, problems),
            b"red" => self.red = threshold(&value, &rule.name, key, problems),
            b"calc" => rule.calculation = expression(&value, rule, key, problems),
            b"warn" => rule.warning = expression(&value, rule, key, problems),
            b"crit" => rule.critical = expression(&value, rule, key, problems),
            b"delay" => delay(&value, &mut rule.delay, problems),
            b"options" => options(&value, &mut rule.no_clear_notification, problems),
            b"repeat" => {
                repeat(&value, &mut rule.repeat, problems);
                definition.custom_repeat = true;
            }
            _ if matches!(key, b"families" | b"charts") => {}
            _ => problems.here(&[
                b" for alarm/template '",
                &rule.name,
                b"' has unknown key '",
                key,
                b"'.",
            ]),
        }
    }

    fn begin_rule(&mut self, value: &[u8], template: bool) {
        let name = alert_name(value);
        if name != value {
            self.problems.add(&[
                b"Health configuration renamed alarm '",
                value,
                b"' to '",
                &name,
                b"'",
            ]);
        }
        self.green = f64::NAN;
        self.red = f64::NAN;
        self.definition = Some(Box::new(Definition {
            rule: Rule {
                name,
                enabled: true,
                template,
                repeat: self.repeat,
                ..Rule::default()
            },
            line: self.problems.line,
            ..Definition::default()
        }));
    }

    fn finish_rule(&mut self) {
        let Some(mut definition) = self.definition.take() else {
            return;
        };
        definition.lookup.finish();
        let rule = &mut definition.rule;
        for (name, number) in [("green", self.green), ("red", self.red)] {
            if number.is_nan() {
                continue;
            }
            for expression in [&mut rule.calculation, &mut rule.warning, &mut rule.critical]
                .into_iter()
                .flatten()
            {
                expression.set_constant(name.as_bytes(), number);
            }
        }
        self.problems.found.push(Item::Rule(definition));
    }
}

fn set(field: &mut Vec<u8>, value: Vec<u8>, rule: &[u8], key: &[u8], problems: &mut Problems<'_>) {
    if !field.is_empty() && *field != value {
        problems.here(&[
            b" for alarm '",
            rule,
            b"' has key '",
            key,
            b"' twice, once with value '",
            field,
            b"' and later with value '",
            &value,
            b"'. Using ('",
            &value,
            b"').",
        ]);
    }
    *field = value;
}

/// Puts a pattern before the ones that the rule has. Without the name of a label the value has to name them.
fn labels(rule: &mut Rule, label: &str, value: &[u8], key: &[u8], problems: &mut Problems<'_>) {
    match value {
        b"*" => return,
        b"!*" | b"!* *" => {
            rule.enabled = false;
            return;
        }
        _ => {}
    }
    if label.is_empty() && !value.contains(&b'=') {
        problems.here(&[
            b" for alarm '",
            &rule.name,
            b"' has key '",
            key,
            b"' with value '",
            value,
            b"' that does not match label=pattern. Ignoring it.",
        ]);
        return;
    }

    let of_host = matches!(
        &*key.to_ascii_lowercase(),
        b"os" | b"hosts" | b"host labels"
    );
    let field = if of_host {
        &mut rule.host_labels
    } else {
        &mut rule.chart_labels
    };
    let mut patterns = label.as_bytes().to_vec();
    if !label.is_empty() {
        patterns.push(b'=');
    }
    patterns.extend_from_slice(value);
    if !field.is_empty() {
        patterns.push(b' ');
        patterns.append(field);
    }
    *field = patterns;
}

fn threshold(value: &[u8], rule: &[u8], key: &[u8], problems: &mut Problems<'_>) -> f64 {
    let (number, length) = number::read(value);
    if length < value.len() {
        problems.here(&[
            b" for alarm '",
            rule,
            b"' at key '",
            key,
            b"' leaves this string unmatched: '",
            &value[length..],
            b"'.",
        ]);
    }
    number
}

fn expression(
    value: &[u8],
    rule: &mut Rule,
    key: &[u8],
    problems: &mut Problems<'_>,
) -> Option<Expression> {
    match Expression::parse(value) {
        Ok(expression) => Some(expression),
        Err(error) => {
            problems.here(&[
                b" for alarm '",
                &rule.name,
                b"' at key '",
                key,
                b"' has non-parseable expression '",
                value,
                b"': remaining characters after expression at '",
                &value[error.at..],
                b"'",
            ]);
            rule.enabled = false;
            None
        }
    }
}

fn unknown_keyword(word: &[u8], problems: &mut Problems<'_>) {
    problems.here(&[b": unknown keyword '", word, b"'"]);
}

fn invalid_value(value: &[u8], word: &[u8], problems: &mut Problems<'_>) {
    problems.here(&[b": invalid value '", value, b"' for '", word, b"' keyword"]);
}

/// Without a `max` it is the longest of the delays after one change, or what an earlier line said if that is more.
fn delay(value: &[u8], delay: &mut Delay, problems: &mut Problems<'_>) {
    let (mut up, mut down, mut max, mut multiplier) = (None, None, None, None);
    let mut words = words(value);
    while let Some(word) = words.next() {
        let value = words.next().unwrap_or_default();
        let target = match &*word.to_ascii_lowercase() {
            b"up" => &mut up,
            b"down" => &mut down,
            b"max" => &mut max,
            b"multiplier" => {
                multiplier = Some(float::read(value)).filter(|m| m.is_finite() && *m > 0.0);
                if multiplier.is_none() {
                    invalid_value(value, word, problems);
                }
                continue;
            }
            _ => {
                unknown_keyword(word, problems);
                continue;
            }
        };
        match duration::seconds(value) {
            Some(seconds) => *target = Some(seconds),
            None => invalid_value(value, word, problems),
        }
    }

    delay.up = up.unwrap_or(0);
    delay.down = down.unwrap_or(0);
    delay.multiplier = multiplier.unwrap_or(1.0);
    match max {
        Some(max) => delay.max = max,
        None => {
            for seconds in [delay.up, delay.down] {
                let longer = delay.multiplied(seconds);
                if (delay.max as f32) < longer {
                    delay.max = longer as i32;
                }
            }
        }
    }
}

/// C reads a word in pieces of 100 characters.
fn options(value: &[u8], no_clear_notification: &mut bool, problems: &mut Problems<'_>) {
    for word in words(value).flat_map(|word| word.chunks(100)) {
        if matches!(
            &*word.to_ascii_lowercase(),
            b"no-clear-notification" | b"no-clear"
        ) {
            *no_clear_notification = true;
        } else {
            problems.add(&[b"Ignoring unknown alarm option '", word, b"'"]);
        }
    }
}

/// Unknown words are ignored, each with the word after it.
fn repeat(value: &[u8], repeat: &mut Repeat, problems: &mut Problems<'_>) {
    let mut words = words(value);
    while let Some(word) = words.next() {
        let value = words.next().unwrap_or_default();
        let target = match &*word.to_ascii_lowercase() {
            b"off" => {
                (repeat.warning, repeat.critical) = (0, 0);
                return;
            }
            b"warning" => &mut repeat.warning,
            b"critical" => &mut repeat.critical,
            _ => continue,
        };
        match duration::seconds(value).map(u32::try_from) {
            Some(Ok(seconds)) => *target = seconds,
            Some(Err(_)) => {
                problems.here(&[b": negative value '", value, b"' for '", word, b"' keyword"])
            }
            None => invalid_value(value, word, problems),
        }
    }
}
