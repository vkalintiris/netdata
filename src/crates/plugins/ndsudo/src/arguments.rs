// SPDX-License-Identifier: GPL-3.0-or-later
//! The one place that checks the arguments of the caller and makes the arguments of the command of them.

use std::ffi::{CString, OsString};

use crate::commands::{Command, Rule, variable_in};
use crate::instance;
use crate::refusal::Refusal;

const LONGEST_INTERVAL_MS: u32 = 60_000;

/// The arguments as text, if all of them consist of the characters that values may have. The Go collector of Fail2ban
/// has the same list.
pub fn checked(words: &[OsString]) -> Result<Vec<&str>, Refusal> {
    let mut result = Vec::with_capacity(words.len());
    for word in words {
        let text = word.to_str().filter(|text| text.bytes().all(is_allowed));
        // Printed with escapes: the message must not carry control characters to a terminal or a log.
        let text =
            text.ok_or_else(|| Refusal::Arguments(format!("invalid characters in {word:?}")))?;
        result.push(text);
    }
    Ok(result)
}

fn is_allowed(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b" _-/.,:=".contains(&byte)
}

/// Puts the values, given as `--variable VALUE`, into the template of the command. Of a variable that is given twice
/// the first value counts.
pub fn fill(command: &Command, given: &[&str]) -> Result<Vec<CString>, Refusal> {
    let mut values = Vec::new();
    for pair in given.chunks(2) {
        let [name, value] = pair else {
            return Err(Refusal::Arguments(format!("no value after {pair:?}")));
        };
        let variable = name
            .strip_prefix("--")
            .filter(|name| {
                command
                    .template
                    .split(' ')
                    .any(|word| variable_in(word) == Some(name))
            })
            .ok_or_else(|| {
                Refusal::Arguments(format!("{} does not take {name:?}", command.name))
            })?;
        values.push((variable, *value));
    }

    let mut arguments = Vec::new();
    for word in command.template.split(' ') {
        let argument = match variable_in(word) {
            None => word.to_owned(),
            Some(variable) => {
                let (_, value) = values
                    .iter()
                    .find(|(name, _)| *name == variable)
                    .ok_or_else(|| {
                        Refusal::Unsatisfied(format!("--{variable} is required, but was not given"))
                    })?;
                checked_value(command.rule_of(variable), variable, value)?
            }
        };
        arguments
            .push(CString::new(argument).map_err(|error| Refusal::Arguments(error.to_string()))?);
    }
    Ok(arguments)
}

/// Applies the rule of the variable, and returns what the command gets.
fn checked_value(rule: Rule, variable: &str, value: &str) -> Result<String, Refusal> {
    match rule {
        Rule::NoLeadingDash if value.starts_with('-') => Err(Refusal::Unsatisfied(format!(
            "the value of variable '--{variable}' must not start with '-'"
        ))),
        Rule::NoLeadingDash | Rule::LeadingDashAllowed => Ok(value.to_owned()),
        Rule::Interval => {
            let digits_only = value.bytes().all(|byte| byte.is_ascii_digit());
            match value.parse() {
                Ok(1..=LONGEST_INTERVAL_MS) if digits_only => Ok(value.to_owned()),
                _ => Err(Refusal::Arguments(format!(
                    "--{variable} must be a number of milliseconds from 1 to {LONGEST_INTERVAL_MS}"
                ))),
            }
        }
        Rule::VarnishInstance => instance::checked(value)
            .map_err(|why| Refusal::Arguments(format!("--{variable} {why}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::find;

    fn filled(name: &str, given: &[&str]) -> Result<Vec<String>, u8> {
        let command = find(name).expect("a command of the table");
        let arguments = fill(command, given).map_err(|refusal| refusal.exit_code())?;
        Ok(arguments
            .into_iter()
            .map(|argument| argument.into_string().expect("text"))
            .collect())
    }

    #[test]
    fn only_harmless_characters_pass() {
        let words = |text: &str| checked(&[OsString::from(text)]).map(|words| words.len());
        assert!(words("").is_ok());
        assert!(words("AZaz09 _-/.,:=").is_ok());
        let allowed = (0..=127u8).filter(|byte| is_allowed(*byte)).count();
        assert_eq!(allowed, 26 + 26 + 10 + 8);
        for bad in [
            "a;b", "a\nb", "a'b", "a\"b", "$a", "`", "a\\b", "*", "@", "{{x}}", "é", "a\u{7f}",
        ] {
            assert!(words(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn invalid_utf8_is_refused_and_printed_with_escapes() {
        use std::os::unix::ffi::OsStringExt;
        let refusal = checked(&[OsString::from_vec(vec![b'a', 0x1b, 0xff])]).expect_err("refused");
        assert!(!refusal.to_string().contains('\u{1b}'));
        assert_eq!(refusal.exit_code(), 2);
    }

    #[test]
    fn a_value_is_one_argument_whatever_it_contains() {
        assert_eq!(
            filled(
                "igt-device-json",
                &["--interval", "900", "--device", "drm:/dev/dri/card0 -o x"]
            ),
            Ok(["-d", "drm:/dev/dri/card0 -o x", "-J", "-s", "900"]
                .map(String::from)
                .to_vec())
        );
        assert_eq!(
            filled("varnishstat-stats", &["--instanceName", ""]),
            Ok(["-1", "-t", "off", "-n", ""].map(String::from).to_vec())
        );
    }

    #[test]
    fn the_first_value_counts() {
        assert_eq!(
            filled(
                "nvme-smart-log",
                &["--device", "/dev/nvme0", "--device", "/dev/nvme1"]
            ),
            Ok(["smart-log", "/dev/nvme0", "--output-format=json"]
                .map(String::from)
                .to_vec())
        );
    }

    #[test]
    fn a_leading_dash_needs_a_rule() {
        assert_eq!(filled("nvme-smart-log", &["--device", "-h"]), Err(5));
        assert_eq!(filled("igt-json", &["--interval", "--help"]), Err(5));
        assert_eq!(
            filled("ethtool-module-info", &["--devname", "-wan0"]),
            Ok(["-m", "-wan0"].map(String::from).to_vec())
        );
    }

    #[test]
    fn missing_and_unknown_arguments_are_refused() {
        assert_eq!(filled("nvme-smart-log", &[]), Err(5));
        assert_eq!(filled("nvme-smart-log", &["--device"]), Err(2));
        assert_eq!(filled("nvme-smart-log", &["device", "/dev/nvme0"]), Err(2));
        assert_eq!(filled("nvme-list", &["--device", "/dev/nvme0"]), Err(2));
        // A fixed word of the template is no variable.
        assert_eq!(filled("smartctl-json-scan", &["--json", "x"]), Err(2));
    }

    #[test]
    fn intervals_are_bounded() {
        let run = |value| filled("powermetrics-thermal", &["--sampleWindowMs", value]).map(|_| ());
        assert_eq!(run("1"), Ok(()));
        assert_eq!(run("60000"), Ok(()));
        for bad in [
            "",
            "0",
            "000",
            "60001",
            "99999999999999999999",
            "-1",
            "1.5",
            "1 ",
        ] {
            assert_eq!(run(bad), Err(2), "{bad:?}");
        }
    }
}
