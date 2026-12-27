// SPDX-License-Identifier: GPL-3.0-or-later
//! The rules of an alert as the configuration page sends them.

use super::lookup::{self, Comparison, DataSource, DimensionGroup, Options, TimeGroup};
use super::value::{Value, c_text};
use super::words::trim;
use super::{Definition, Lookup};
use crate::expression::Expression;
use crate::rule::{Delay, Rule};
use crate::text::is_space;

/// What becomes of a member that is not there, or has another type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// Its value stays as it is.
    Optional,
    /// It is an error.
    Required,
    /// Another type is an error.
    Strict,
}

/// What a payload gives.
#[derive(Debug)]
pub struct Payload {
    /// The error is for whoever sent the payload.
    pub definitions: Result<Vec<Definition>, Vec<u8>>,
    /// Messages for the log, also when the payload is refused.
    pub warnings: Vec<Vec<u8>>,
}

/// The program that sends the messages runs through a shell with the recipient of the alert. So the configuration page, which
/// remote users can reach, must not choose it. Alert files can set any.
#[derive(Debug, Clone, Copy)]
pub struct Program<'a> {
    /// That of the Agent. A payload may name it, or none.
    pub own: &'a [u8],
    /// The payload is an alert that was saved, maybe before there was this rule: it is kept without its program.
    pub is_saved: bool,
}

/// Reads the rules of an alert. `name` is that of the alert, whatever the payload says; empty if it is not known.
pub fn read_payload(text: &[u8], name: &[u8], need: Need, program: Program<'_>) -> Payload {
    let mut reader = Reader::default();
    let definitions = reader
        .alert(text, name, need)
        .and_then(|definitions| reader.restrict_program(definitions, program));
    Payload {
        definitions: definitions.ok_or(reader.error),
        warnings: reader.warnings,
    }
}

/// `None` says that the text of the error is written.
type Read<T> = Option<T>;

#[derive(Default)]
struct Reader {
    /// An option that is not known adds a text here, too, but the alert is read.
    error: Vec<u8>,
    warnings: Vec<Vec<u8>>,
}

/// A member of an object, with the place of the object for messages.
#[derive(Clone, Copy)]
struct Place<'a> {
    object: &'a Value,
    path: &'a str,
    need: Need,
}

impl<'a> Place<'a> {
    fn needing(self, need: Need) -> Self {
        Self { need, ..self }
    }
}

impl Reader {
    fn fail<T>(&mut self, parts: &[&[u8]]) -> Read<T> {
        self.error.extend(parts.concat());
        None
    }

    /// `kind` is the text after the name of a member that is missing.
    fn member<'a>(&mut self, at: Place<'a>, name: &str, kind: &str) -> Read<Option<&'a Value>> {
        let value = at.object.get(name);
        if value.is_none() && at.need == Need::Required {
            let place = [at.path, ".", name].concat();
            return self.fail(&[b"missing '", place.as_bytes(), b"'", kind.as_bytes()]);
        }
        Some(value)
    }

    /// The error of a member of another type, if that is one. `why` is the text before the name of the member.
    fn other_type<T>(
        &mut self,
        at: Place<'_>,
        name: &str,
        why: &str,
        kind: &str,
    ) -> Read<Option<T>> {
        if at.need == Need::Optional {
            return Some(None);
        }
        let place = [why, " '", at.path, ".", name, "'", kind].concat();
        self.fail(&[place.as_bytes()])
    }

    fn boolean(&mut self, at: Place<'_>, name: &str, target: &mut bool) -> Read<()> {
        let Some(value) = self.member(at, name, " boolean")? else {
            return Some(());
        };
        *target = match value {
            Value::Boolean(value) => *value,
            Value::Integer(number) => *number != 0,
            Value::Large(_) => true,
            Value::Double(number) => *number != 0.0,
            Value::Null => false,
            Value::Text(text) => {
                let text = c_text(text);
                match text.to_ascii_lowercase().as_slice() {
                    b"true" | b"yes" | b"on" => true,
                    b"false" | b"no" | b"off" => false,
                    _ => {
                        let place = [at.path, ".", name].concat();
                        return self.fail(&[
                            b"invalid boolean string '",
                            text,
                            b"' for '",
                            place.as_bytes(),
                            b"'",
                        ]);
                    }
                }
            }
            Value::List(_) | Value::Object(_) => self
                .other_type(at, name, "cannot convert to boolean for", "")?
                .unwrap_or(*target),
        };
        Some(())
    }

    fn text(&mut self, at: Place<'_>, name: &str, target: &mut Vec<u8>) -> Read<()> {
        let Some(value) = self.member(at, name, "")? else {
            return Some(());
        };
        let text = match value.scalar_text() {
            Some(text) => Some(text),
            None => self.other_type(at, name, "cannot convert to string for", "")?,
        };
        if let Some(text) = text {
            *target = text;
        }
        Some(())
    }

    /// A pattern for labels; `*` is none.
    fn pattern(&mut self, at: Place<'_>, name: &str, target: &mut Vec<u8>) -> Read<()> {
        match self.member(at, name, " string")? {
            None => {}
            Some(Value::Text(text)) => {
                *target = match c_text(text) {
                    b"*" => Vec::new(),
                    text => text.into(),
                }
            }
            Some(_) => {
                self.other_type::<()>(at, name, "invalid type for", " string")?;
            }
        }
        Some(())
    }

    fn expression(
        &mut self,
        at: Place<'_>,
        name: &str,
        target: &mut Option<Expression>,
    ) -> Read<()> {
        match self.member(at, name, " expression")? {
            None => {}
            Some(Value::Text(text)) => match c_text(text) {
                b"" | b"*" => {}
                text => match Expression::parse(text) {
                    Ok(expression) => *target = Some(expression),
                    Err(error) => {
                        let place = [at.path, ".", name].concat();
                        return self.fail(&[
                            b"expression '",
                            place.as_bytes(),
                            b"' has a non-parseable expression '",
                            text,
                            b"': remaining characters after expression at '",
                            &text[error.at..],
                            b"'",
                        ]);
                    }
                },
            },
            Some(_) => {
                self.other_type::<()>(at, name, "invalid type for", " expression")?;
            }
        }
        Some(())
    }

    /// One of the words that `parse` knows. Any other is the first one, `default`, with a message; `what` it is.
    fn choice<T>(
        &mut self,
        at: Place<'_>,
        name: &str,
        target: &mut T,
        parse: impl Fn(&[u8]) -> Option<T>,
        default: T,
        what: Option<&str>,
    ) -> Read<()> {
        match self.member(at, name, " enum")? {
            None => {}
            Some(Value::Text(text)) => {
                let text = c_text(text);
                *target = parse(text).unwrap_or_else(|| {
                    if let Some(what) = what
                        && !text.is_empty()
                    {
                        self.warnings
                            .push([what.as_bytes(), b" '", text, b"' is not valid"].concat());
                    }
                    default
                });
            }
            Some(_) => {
                self.other_type::<()>(at, name, "invalid type for", " enum")?;
            }
        }
        Some(())
    }

    /// The bits of a list of words.
    fn bits(
        &mut self,
        at: Place<'_>,
        name: &str,
        target: &mut u64,
        parse: impl Fn(&[u8]) -> u64,
    ) -> Read<()> {
        let place = [at.path, ".", name].concat();
        match self.member(at, name, " array")? {
            None => {}
            Some(Value::List(words)) => {
                *target = 0;
                for (index, word) in words.iter().enumerate() {
                    let index = index.to_string();
                    let Value::Text(word) = word else {
                        return self.fail(&[
                            b"invalid type for '",
                            place.as_bytes(),
                            b"' at index ",
                            index.as_bytes(),
                        ]);
                    };
                    let word = c_text(word);
                    let bit = parse(word);
                    if bit == 0 {
                        self.fail::<()>(&[
                            b"unknown option '",
                            word,
                            b"' in '",
                            place.as_bytes(),
                            b"' at index ",
                            index.as_bytes(),
                        ]);
                    }
                    *target |= bit;
                }
            }
            Some(_) => {
                self.other_type::<()>(at, name, "invalid type for", " array")?;
            }
        }
        Some(())
    }

    fn integer(&mut self, at: Place<'_>, name: &str, target: &mut i64) -> Read<()> {
        let Some(value) = self.member(at, name, "")? else {
            return Some(());
        };
        let place = [at.path, ".", name].concat();
        *target = match value {
            Value::Null => 0,
            Value::Integer(number) => *number,
            Value::Large(_) => i64::MAX,
            Value::Double(number) if (-(2f64.powi(63))..2f64.powi(63)).contains(number) => {
                *number as i64
            }
            Value::Boolean(value) => i64::from(*value),
            Value::Text(text) => {
                let text = c_text(text);
                match c_integer(text) {
                    Some(number) => number,
                    None => {
                        return self.fail(&[
                            b"cannot convert string '",
                            text,
                            b"' to int64 for '",
                            place.as_bytes(),
                            b"'",
                        ]);
                    }
                }
            }
            Value::Double(_) => {
                return self.fail(&[b"cannot convert to int64 for '", place.as_bytes(), b"'"]);
            }
            Value::List(_) | Value::Object(_) => self
                .other_type(at, name, "cannot convert to int64 for", "")?
                .unwrap_or(*target),
        };
        Some(())
    }

    /// A number from `least` to the largest `i32`.
    fn seconds(&mut self, at: Place<'_>, name: &str, target: &mut i32, least: i32) -> Read<()> {
        let mut number = i64::from(*target);
        self.integer(at, name, &mut number)?;
        let range = i64::from(least)..=i64::from(i32::MAX);
        if !range.contains(&number) {
            let text = format!(
                "value for '{}.{name}' is outside range [{least}, {}]",
                at.path,
                i32::MAX
            );
            return self.fail(&[text.as_bytes()]);
        }
        *target = number as i32;
        Some(())
    }

    fn double(&mut self, at: Place<'_>, name: &str, target: &mut f64) -> Read<()> {
        let Some(value) = self.member(at, name, "")? else {
            return Some(());
        };
        *target = match value {
            Value::Null => f64::NAN,
            Value::Double(number) => *number,
            Value::Integer(number) => *number as f64,
            Value::Large(_) => i64::MAX as f64,
            Value::Boolean(value) => f64::from(u8::from(*value)),
            Value::Text(text) => {
                let text = c_text(text);
                match c_double(text) {
                    Some(number) => number,
                    None => {
                        let place = [at.path, ".", name].concat();
                        return self.fail(&[
                            b"cannot convert string '",
                            text,
                            b"' to double for '",
                            place.as_bytes(),
                            b"'",
                        ]);
                    }
                }
            }
            Value::List(_) | Value::Object(_) => self
                .other_type(at, name, "cannot convert to double for", "")?
                .unwrap_or(*target),
        };
        Some(())
    }

    /// Reads an object in the object, if there is one, with `read`.
    fn object(
        &mut self,
        at: Place<'_>,
        name: &str,
        read: impl FnOnce(&mut Self, Place<'_>) -> Read<()>,
    ) -> Read<()> {
        match self.member(at, name, " object")? {
            None => Some(()),
            Some(object @ Value::Object(_)) => {
                let path = match at.path {
                    "" => name.to_owned(),
                    path => [path, ".", name].concat(),
                };
                let path = &path;
                read(self, Place { object, path, ..at })
            }
            Some(_) => self
                .other_type(at, name, "not an object", "")
                .map(|_: Option<()>| ()),
        }
    }

    fn alert(&mut self, text: &[u8], name: &[u8], need: Need) -> Read<Vec<Definition>> {
        let payload = match Value::parse(text) {
            Ok(payload) => payload,
            Err(why) => return self.fail(&[b"failed to parse json payload: ", why.as_bytes()]),
        };
        let at = Place {
            object: &payload,
            path: "",
            need,
        };

        let mut version = 0;
        self.version(at, &mut version)?;
        if version != 1 {
            return self.fail(&[b"unsupported document version"]);
        }

        let mut own_name = Vec::new();
        let name_need = if name.is_empty() && need == Need::Required {
            Need::Required
        } else {
            Need::Optional
        };
        self.text(at.needing(name_need), "name", &mut own_name)?;

        let mut definitions = match payload.get("rules") {
            None => return self.fail(&[b"the rules array is missing"]),
            Some(Value::List(rules)) => rules
                .iter()
                .map(|object| self.rule(Place { object, ..at }))
                .collect::<Read<Vec<Definition>>>()?,
            Some(_) => return self.fail(&[b"member 'rules' is not an array"]),
        };
        if definitions.is_empty() {
            // C begins with one
            definitions.push(empty());
        }

        let name = if name.is_empty() { &own_name } else { name };
        for (index, definition) in definitions.iter_mut().enumerate() {
            definition.rule.name = name.to_vec();
            if definition.rule.after == 0
                && definition.rule.calculation.is_none()
                && need != Need::Optional
            {
                let text = format!("Item {index} has neither database lookup nor calculation");
                return self.fail(&[text.as_bytes()]);
            }
            definition.lookup.set_overlapping_options();
        }
        Some(definitions)
    }

    fn restrict_program(
        &mut self,
        mut definitions: Vec<Definition>,
        program: Program<'_>,
    ) -> Read<Vec<Definition>> {
        let mut lost = 0;
        for (index, definition) in definitions.iter_mut().enumerate() {
            if definition.exec.is_empty() || definition.exec == program.own {
                continue;
            }
            if !program.is_saved {
                let text = format!(
                    "rule {index}: the notification program cannot be set through dynamic configuration; \
                     leave 'execute' empty, the agent uses its own"
                );
                return self.fail(&[text.as_bytes()]);
            }
            definition.exec.clear();
            lost += 1;
        }
        if lost > 0 {
            let text = format!(
                "' sets a custom notification program in {lost} rule(s); using the agent's default instead. \
                 Save the alert again to remove this message."
            );
            let name = &definitions[0].rule.name;
            self.warnings.push(
                [
                    b"HEALTH DYNCFG: saved alert prototype '",
                    &name[..],
                    text.as_bytes(),
                ]
                .concat(),
            );
        }
        Some(definitions)
    }

    /// A number without a sign.
    fn version(&mut self, at: Place<'_>, target: &mut i64) -> Read<()> {
        let value = self.member(at, "format_version", "")?;
        let place = [at.path, ".format_version"].concat();
        match value {
            Some(Value::Integer(number)) => *target = (*number).max(0),
            Some(Value::Double(number)) if !(0.0..2f64.powi(64)).contains(number) => {
                return self.fail(&[b"cannot convert to uint64 for '", place.as_bytes(), b"'"]);
            }
            Some(Value::Text(text)) if text.starts_with(b"-") => {
                return self.fail(&[
                    b"cannot convert negative string '",
                    c_text(text),
                    b"' to uint64 for '",
                    place.as_bytes(),
                    b"'",
                ]);
            }
            Some(Value::Text(text)) if c_integer(c_text(text)).is_none() => {
                return self.fail(&[
                    b"cannot convert string '",
                    c_text(text),
                    b"' to uint64 for '",
                    place.as_bytes(),
                    b"'",
                ]);
            }
            Some(Value::List(_) | Value::Object(_)) => {
                self.other_type::<()>(at, "format_version", "cannot convert to uint64 for", "")?;
            }
            _ => self.integer(at, "format_version", target)?,
        }
        Some(())
    }

    fn rule(&mut self, at: Place<'_>) -> Read<Definition> {
        let mut definition = empty();
        self.boolean(at, "enabled", &mut definition.rule.enabled)?;
        let mut kind = Vec::new();
        self.text(at, "type", &mut kind)?;
        kind.truncate(31);
        definition.rule.template = match &*kind {
            b"template" => true,
            b"instance" => false,
            _ => {
                return self.fail(&[
                    b"type is '",
                    &kind,
                    b"', but it can only be 'instance' or 'template'",
                ]);
            }
        };
        self.object(at, "config", |reader, at| {
            reader.config(at, &mut definition)
        })?;
        Some(definition)
    }

    fn config(&mut self, at: Place<'_>, definition: &mut Definition) -> Read<()> {
        let optional = at.needing(Need::Optional);
        self.text(optional, "summary", &mut definition.rule.summary)?;
        self.text(optional, "info", &mut definition.rule.info)?;
        self.text(optional, "type", &mut definition.kind)?;
        self.text(optional, "component", &mut definition.component)?;
        self.text(optional, "classification", &mut definition.class)?;

        self.object(at, "value", |reader, at| reader.value(at, definition))?;
        let rule = &mut definition.rule;
        self.object(optional, "conditions", |reader, at| {
            reader.expression(at, "warning_condition", &mut rule.warning)?;
            reader.expression(at, "critical_condition", &mut rule.critical)
        })?;
        self.object(optional, "action", |reader, at| {
            reader.action(at, definition)
        })?;
        self.object(at, "match", |reader, at| {
            reader.matches(at, &mut definition.rule)
        })
    }

    fn matches(&mut self, at: Place<'_>, rule: &mut Rule) -> Read<()> {
        self.text(at, "on", &mut rule.on)?;
        if rule.on.is_empty() && at.need != Need::Optional {
            return self.fail(&[b"member '", at.path.as_bytes(), b".on' cannot be empty"]);
        }
        self.pattern(at, "host_labels", &mut rule.host_labels)?;
        self.pattern(at, "instance_labels", &mut rule.chart_labels)
    }

    fn value(&mut self, at: Place<'_>, definition: &mut Definition) -> Read<()> {
        self.object(at, "database_lookup", |reader, at| {
            reader.lookup(at, &mut definition.rule, &mut definition.lookup)
        })?;
        let optional = at.needing(Need::Optional);
        self.expression(optional, "calculation", &mut definition.rule.calculation)?;
        self.text(optional, "units", &mut definition.units)?;

        let mut every = 0;
        self.integer(at, "update_every", &mut every)?;
        let path = at.path.as_bytes();
        if every < 0 {
            return self.fail(&[b"negative value for '", path, b".update_every'"]);
        }
        match i32::try_from(every) {
            Ok(every) => definition.rule.every = every,
            Err(_) => {
                let maximum = i32::MAX.to_string();
                return self.fail(&[
                    b"value for '",
                    path,
                    b".update_every' exceeds maximum ",
                    maximum.as_bytes(),
                ]);
            }
        }
        Some(())
    }

    fn lookup(&mut self, at: Place<'_>, rule: &mut Rule, lookup: &mut Lookup) -> Read<()> {
        self.seconds(at, "after", &mut rule.after, i32::MIN)?;
        self.seconds(at, "before", &mut rule.before, i32::MIN)?;
        self.choice(
            at,
            "time_group",
            &mut lookup.group,
            TimeGroup::parse,
            TimeGroup::default(),
            None,
        )?;
        self.choice(
            at,
            "dims_group",
            &mut lookup.dimension_group,
            DimensionGroup::parse,
            DimensionGroup::Sum,
            Some("Alert lookup dimensions grouping"),
        )?;
        self.choice(
            at,
            "data_source",
            &mut lookup.source,
            DataSource::parse,
            DataSource::Samples,
            Some("Alert data source"),
        )?;

        if lookup.group.has_condition() {
            self.condition(at, lookup)?;
        } else if lookup.group.has_operand() {
            self.double(at, "time_group_value", &mut lookup.operand)?;
        }

        self.bits(at, "options", &mut lookup.options.0, |word| {
            Options::named(word).0
        })?;
        self.text(at, "dimensions", &mut lookup.dimensions)
    }

    /// The condition as a text decides, if there is one. Older payloads have only an operator and a number.
    fn condition(&mut self, at: Place<'_>, lookup: &mut Lookup) -> Read<()> {
        let written = at.object.get("time_group_options");
        let old = match written {
            Some(_) => at.needing(Need::Strict),
            None => at,
        };
        self.choice(
            old,
            "time_group_condition",
            &mut lookup.comparison,
            Comparison::parse,
            Comparison::Equal,
            Some("Alert lookup condition"),
        )?;
        let Some(written) = written else {
            self.double(at, "time_group_value", &mut lookup.operand)?;
            // nothing to compare with is 0
            if !lookup.operand.is_finite() {
                lookup.operand = 0.0;
            }
            return Some(());
        };

        let place = [at.path, ".time_group_options"].concat();
        let place = place.as_bytes();
        let Value::Text(written) = written else {
            return self.fail(&[b"invalid type for '", place, b"' string"]);
        };
        if written.contains(&0) {
            return self.fail(&[b"invalid condition in '", place, b"'"]);
        }
        let written = trim(written);
        let Some((comparison, operand)) = lookup::condition(written) else {
            return self.fail(&[b"invalid condition '", written, b"' in '", place, b"'"]);
        };
        self.double(old, "time_group_value", &mut lookup.operand)?;
        lookup.condition = written.to_vec();
        lookup.comparison = comparison;
        lookup.operand = operand.unwrap_or(f64::NAN);
        Some(())
    }

    fn action(&mut self, at: Place<'_>, definition: &mut Definition) -> Read<()> {
        let rule = &mut definition.rule;
        let mut options = 0;
        self.bits(at, "options", &mut options, |word| {
            u64::from(word == b"no-clear-notification")
        })?;
        rule.no_clear_notification = options != 0;
        self.text(at, "execute", &mut definition.exec)?;
        self.text(at, "recipient", &mut definition.recipient)?;
        self.object(at, "delay", |reader, at| reader.delay(at, &mut rule.delay))?;
        self.object(at, "repeat", |reader, at| {
            reader.boolean(at, "enabled", &mut definition.custom_repeat)?;
            let (mut warning, mut critical) = (0, 0);
            reader.seconds(at, "warning", &mut warning, 0)?;
            reader.seconds(at, "critical", &mut critical, 0)?;
            rule.repeat.warning = warning.unsigned_abs();
            rule.repeat.critical = critical.unsigned_abs();
            Some(())
        })
    }

    fn delay(&mut self, at: Place<'_>, delay: &mut Delay) -> Read<()> {
        self.seconds(at, "up", &mut delay.up, i32::MIN)?;
        self.seconds(at, "down", &mut delay.down, i32::MIN)?;
        self.seconds(at, "max", &mut delay.max, i32::MIN)?;

        let mut multiplier = f64::from(delay.multiplier);
        self.double(at, "multiplier", &mut multiplier)?;
        if multiplier.is_nan() || multiplier.abs() > f64::from(f32::MAX) {
            return self.fail(&[
                b"non-finite or out-of-range value for '",
                at.path.as_bytes(),
                b".multiplier'",
            ]);
        }
        delay.multiplier = match at.object.get("multiplier") {
            // rounded once
            Some(Value::Integer(number)) => *number as f32,
            _ => multiplier as f32,
        };
        Some(())
    }
}

/// A rule of a payload before anything is read: all is 0, also what has another default in a file.
fn empty() -> Definition {
    let mut definition = Definition::default();
    definition.rule.delay.multiplier = 0.0;
    definition
}

/// The whole text as `strtoll()` reads it.
fn c_integer(text: &[u8]) -> Option<i64> {
    let start = text.iter().take_while(|c| is_space(**c)).count();
    std::str::from_utf8(&text[start..]).ok()?.parse().ok()
}

/// The whole text as `strtod()` reads it, but no hexadecimal numbers. `None` also if a number is too large or too small.
fn c_double(text: &[u8]) -> Option<f64> {
    let start = text.iter().take_while(|c| is_space(**c)).count();
    let text = std::str::from_utf8(&text[start..]).ok()?;
    let number: f64 = text.parse().ok()?;
    let mantissa = text.split(['e', 'E']).next().unwrap_or_default();
    let is_zero = !mantissa.bytes().any(|c| matches!(c, b'1'..=b'9'));
    let is_infinite = text.trim_start_matches(['+', '-']).starts_with(['i', 'I']);
    let is_lost =
        number.is_subnormal() || number == 0.0 && !is_zero || number.is_infinite() && !is_infinite;
    (!is_lost).then_some(number)
}
