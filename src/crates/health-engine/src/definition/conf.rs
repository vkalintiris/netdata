// SPDX-License-Identifier: GPL-3.0-or-later
//! Rules as the text of an alert file, for the users of the configuration page.

use super::Definition;
use super::words::single_spaced;
use crate::expression::Expression;

/// The lines of the rules, under the name of the first one. Numbers have two digits after the point.
pub fn write_file(definitions: &[Definition]) -> Vec<u8> {
    let name = definitions
        .first()
        .map_or(&b""[..], |first| &first.rule.name);
    let mut text = Vec::new();
    for (index, definition) in definitions.iter().enumerate() {
        if index > 0 {
            text.push(b'\n');
        }
        write_rule(&mut text, name, definition);
    }
    text
}

fn write_rule(text: &mut Vec<u8>, name: &[u8], definition: &Definition) {
    let rule = &definition.rule;
    line(text, if rule.template { "template" } else { "alarm" }, name);
    line(text, "on", &rule.on);
    given(text, "class", &definition.class);
    given(text, "type", &definition.kind);
    given(text, "component", &definition.component);
    given(text, "host labels", &rule.host_labels);
    given(text, "chart labels", &rule.chart_labels);
    if rule.after != 0 {
        line(text, "lookup", &lookup(definition));
    }
    expression(text, "calc", &rule.calculation);
    given(text, "units", &definition.units);
    if rule.every != 0 {
        line(text, "every", duration(rule.every).as_bytes());
    }
    expression(text, "warn", &rule.warning);
    expression(text, "crit", &rule.critical);

    let delay = &rule.delay;
    if delay.up != 0 || delay.down != 0 {
        let mut words = Vec::new();
        for (word, seconds) in [("up", delay.up), ("down", delay.down)] {
            if seconds != 0 {
                words.push(format!("{word} {}", duration(seconds)));
            }
        }
        if delay.multiplier != 0.0 {
            words.push(format!("multiplier {:.2}", delay.multiplier));
        }
        if delay.max != 0 {
            words.push(format!("max {}", duration(delay.max)));
        }
        line(text, "delay", words.join(" ").as_bytes());
    }
    if rule.no_clear_notification {
        // Users may have scripts that read this: without a space, as ever.
        text.extend_from_slice(format!("{:>13}:no-clear-notification\n", "options").as_bytes());
    }
    if definition.custom_repeat {
        let (warning, critical) = (rule.repeat.warning, rule.repeat.critical);
        let words = if warning == 0 && critical == 0 {
            "off".to_owned()
        } else {
            // C prints them as signed numbers.
            let seconds = |seconds: u32| duration(seconds.cast_signed());
            format!(
                "warning {} critical {}",
                seconds(warning),
                seconds(critical)
            )
        };
        line(text, "repeat", words.as_bytes());
    }
    given(text, "summary", &rule.summary);
    given(text, "info", &rule.info);
    given(text, "to", &definition.recipient);
}

fn line(text: &mut Vec<u8>, key: &str, value: &[u8]) {
    text.extend_from_slice(format!("{key:>13}: ").as_bytes());
    text.extend_from_slice(value);
    text.push(b'\n');
}

fn given(text: &mut Vec<u8>, key: &str, value: &[u8]) {
    if !value.is_empty() {
        line(text, key, value);
    }
}

fn expression(text: &mut Vec<u8>, key: &str, expression: &Option<Expression>) {
    if let Some(expression) = expression {
        line(text, key, expression.source());
    }
}

fn lookup(definition: &Definition) -> Vec<u8> {
    let lookup = &definition.lookup;
    let mut text = lookup.group.name().as_bytes().to_vec();
    if lookup.group.has_condition() {
        text.push(b'(');
        if lookup.condition.is_empty() {
            text.extend_from_slice(lookup.comparison.name().as_bytes());
            text.extend_from_slice(two_digits(lookup.operand).as_bytes());
        } else {
            text.extend_from_slice(&single_spaced(&lookup.condition));
        }
        text.push(b')');
    } else if lookup.group.has_operand() {
        text.extend_from_slice(format!("({})", two_digits(lookup.operand)).as_bytes());
    }
    text.extend_from_slice(format!(" {}", duration(definition.rule.after)).as_bytes());
    if definition.rule.before != 0 {
        text.extend_from_slice(format!(" at {}", duration(definition.rule.before)).as_bytes());
    }
    if lookup.options.0 != 0 {
        text.push(b' ');
        let names: Vec<_> = lookup.options.names().collect();
        text.extend_from_slice(names.join(" ").as_bytes());
    }
    if !lookup.dimensions.is_empty() {
        text.extend_from_slice(b" of ");
        text.extend_from_slice(&lookup.dimensions);
    }
    text
}

fn two_digits(number: f64) -> String {
    // C has other words for numbers that are none.
    format!("{number:.2}").to_ascii_lowercase()
}

/// In the largest unit that leaves a whole number.
fn duration(seconds: i32) -> String {
    match seconds {
        _ if seconds % 3600 == 0 => format!("{}h", seconds / 3600),
        _ if seconds % 60 == 0 => format!("{}m", seconds / 60),
        _ => format!("{seconds}s"),
    }
}
