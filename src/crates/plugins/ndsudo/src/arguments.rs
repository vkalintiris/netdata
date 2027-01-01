// SPDX-License-Identifier: GPL-3.0-or-later
//! The one place that checks the arguments of the caller and makes the arguments of the command of them.

use std::ffi::{CString, OsString};
use std::os::unix::ffi::OsStrExt;

use crate::commands::{self, Command, IGT_INTERVAL, Rule, variable_in};
use crate::device;
use crate::instance;
use crate::refusal::Refusal;

/// The arguments as text, if all of them consist of the characters that values may have. The Go collector of Fail2ban
/// has the same list.
pub fn checked(words: &[OsString]) -> Result<Vec<&str>, Refusal> {
    let registry = number_of_registry_path(words);
    let mut result = Vec::with_capacity(words.len());
    // The name of this program counts as number 0.
    for (number, word) in (1..).zip(words) {
        let more = if registry == Some(number) {
            device::REGISTRY_CHARACTERS
        } else {
            &[]
        };
        let mut bytes = word.as_bytes().iter();
        let invalid = bytes.find(|byte| !is_allowed(**byte) && !more.contains(byte));
        match (invalid, word.to_str()) {
            (None, Some(text)) => result.push(text),
            (invalid, _) => {
                return Err(Refusal::Characters {
                    number,
                    byte: invalid.copied().unwrap_or(0),
                });
            }
        }
    }
    Ok(result)
}

/// Which word is a path in the registry of IOKit, if the command takes one. Only the first value of the variable can be
/// it, since only that one counts.
fn number_of_registry_path(words: &[OsString]) -> Option<usize> {
    let name = words.iter().find(|word| *word != "--test")?;
    let command = commands::find(name.to_str()?)?;
    let mut rules = command.rules.iter();
    let (variable, _) = rules.find(|(_, rule)| *rule == Rule::SmartctlDevice)?;
    let option = OsString::from(format!("--{variable}"));
    let value = words.iter().position(|word| *word == option)? + 1;
    let path = words.get(value)?.to_str()?;
    device::starts_in_registry(path).then_some(value + 1)
}

fn is_allowed(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b" _-/.,:=".contains(&byte)
}

/// Puts the values, given as `--variable VALUE`, into the template of the command. Of a variable that is given twice
/// the first value counts.
pub fn fill(command: &Command, given: &[&str]) -> Result<Vec<CString>, Refusal> {
    let takes = |name: &str| {
        let mut words = command.template.split(' ');
        words.any(|word| variable_in(word) == Some(name))
    };
    let refuse = |why: String| Refusal::Arguments(format!("{} {why}", command.name));
    if !given.is_empty()
        && !command
            .template
            .split(' ')
            .any(|word| variable_in(word).is_some())
    {
        return Err(refuse("takes no arguments".into()));
    }

    let mut values = Vec::new();
    for pair in given.chunks(2) {
        let [name, value] = pair else {
            return Err(refuse(format!("got no value after {pair:?}")));
        };
        let variable = name
            .strip_prefix("--")
            .filter(|name| takes(name))
            .ok_or_else(|| refuse(format!("does not take {name:?}")))?;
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
                        Refusal::Unsatisfied(format!(
                            "variable '--{variable}' is required, but was not provided in the command line parameters"
                        ))
                    })?;
                checked_value(command, variable, value)?
            }
        };
        arguments
            .push(CString::new(argument).map_err(|error| Refusal::Arguments(error.to_string()))?);
    }
    Ok(arguments)
}

/// The same for a path that does not exist and for one that is something else.
const NOT_A_DEVICE: &str = "is not a device that this command may read";

/// Applies the rule of the variable, and returns what the command gets.
fn checked_value(command: &Command, variable: &str, value: &str) -> Result<String, Refusal> {
    let refuse = |why: &str| Refusal::Arguments(format!("{}: --{variable} {why}", command.name));
    let known = |is_known: bool, why: &str| {
        let value = is_known.then(|| value.to_owned());
        value.ok_or_else(|| refuse(why))
    };
    let rule = command.rule_of(variable);
    let may_start_with_dash = matches!(rule, Rule::LeadingDashAllowed | Rule::VarnishInstance);
    if value.starts_with('-') && !may_start_with_dash {
        return Err(Refusal::Unsatisfied(format!(
            "the value of variable '--{variable}' must not start with '-'"
        )));
    }
    match rule {
        Rule::NoLeadingDash | Rule::LeadingDashAllowed => Ok(value.to_owned()),
        Rule::SmartctlDevice => known(
            device::is_disk_or_controller(value) || device::is_in_registry(value),
            NOT_A_DEVICE,
        ),
        Rule::NvmeDevice => known(device::is_nvme(value), NOT_A_DEVICE),
        Rule::SmartctlType => known(
            device::is_smartctl_type(value),
            "is not one of the types in --help",
        ),
        Rule::IgtInterval => known(
            device::is_in(IGT_INTERVAL, value),
            "is not a number in the range in --help",
        ),
        Rule::VarnishInstance => instance::checked(value).map_err(|why| refuse(&why)),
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

    /// The cases of `tests/ndsudo-macos.sh` that depend on the place of the word.
    #[test]
    #[cfg(target_os = "macos")]
    fn names_in_the_registry_have_characters_of_their_own() {
        let path = "IOService:/ExampleController(Example)@0/Namespace@1";
        let refused = |words: &[&str]| {
            let words: Vec<OsString> = words.iter().map(OsString::from).collect();
            checked(&words).is_err()
        };
        let probe = "smartctl-json-sat-probe";
        for good in [
            &[probe, "--deviceName", path][..],
            &[
                "--test",
                probe,
                "--powerMode",
                "never",
                "--deviceName",
                path,
            ],
            &[probe, "--deviceName", path, "--deviceName", "/dev/disk0"],
        ] {
            assert!(!refused(good), "{good:?}");
        }
        for bad in [
            &[probe, "--deviceName", "/dev/disk0", "--deviceName", path][..],
            &[probe, "--deviceName", path, "--powerMode", path],
            &[probe, "--powerMode", path],
            &[probe, "--deviceName", "disk(Example)@0"],
            &[probe, "--deviceName", "IOService:/Example;Controller@0"],
            &[probe, "--deviceName"],
            &["nvme-smart-log", "--device", path],
            &["smartctl-json-scan", "--deviceName", path],
            &["no-such-command", "--deviceName", path],
            &[path],
        ] {
            let has_path = bad.contains(&path) || bad.len() > 2;
            assert_eq!(refused(bad), has_path, "{bad:?}");
        }
        let given = ["--deviceName", path, "--powerMode", "never"];
        let arguments = filled(probe, &given).expect("accepted");
        assert!(arguments.contains(&path.to_owned()));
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
    fn devices_types_and_intervals_have_rules() {
        let smartctl = |name: &str, kind: &str| {
            let given = [
                "--deviceName",
                name,
                "--deviceType",
                kind,
                "--powerMode",
                "never",
            ];
            filled("smartctl-json-device-info", &given).map(|_| ())
        };
        // Only some systems have NVMe under this name for smartctl too.
        let disk = if cfg!(target_os = "macos") {
            "/dev/disk0"
        } else {
            "/dev/nvme0"
        };
        let nvme = |name: &str| filled("nvme-smart-log", &["--device", name]).map(|_| ());
        let igt = |interval: &str| filled("igt-json", &["--interval", interval]).map(|_| ());
        assert_eq!(smartctl(disk, "sat+megaraid,3"), Ok(()));
        assert_eq!(smartctl(disk, "jmb39x,0"), Err(2));
        assert_eq!(smartctl("/etc/passwd", "sat"), Err(2));
        assert_eq!(smartctl(disk, "-x"), Err(5));
        assert_eq!(nvme("/dev/nvme0n1"), Ok(()));
        assert_eq!(nvme("/dev/null"), Err(2));
        assert_eq!(igt("2500"), Ok(()));
        assert_eq!(igt("0"), Err(2));
        assert_eq!(igt("-1"), Err(5));
        let probe = ["--deviceName", "/etc/passwd", "--powerMode", "never"];
        assert_eq!(filled("smartctl-json-sat-probe", &probe), Err(2));
    }

    #[test]
    fn a_refused_path_says_nothing_about_what_is_there() {
        let command = find("smartctl-json-sat-probe").expect("a command of the table");
        let message = |name: &str| {
            fill(command, &["--deviceName", name, "--powerMode", "never"])
                .expect_err("refused")
                .to_string()
        };
        let missing = message("/dev/no-such-device");
        for name in [
            "/dev/null",
            "/dev/disk",
            "/dev/fd/0",
            "/etc/passwd",
            "/root/x",
        ] {
            assert_eq!(message(name), missing);
        }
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
}
