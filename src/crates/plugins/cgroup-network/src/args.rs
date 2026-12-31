// SPDX-License-Identifier: GPL-3.0-or-later
//! The command line.

use std::ffi::{OsStr, OsString};

#[derive(Debug, PartialEq, Eq)]
pub enum Target {
    Pid(i32),
    Cgroup(OsString),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Find(Target),
    Version,
    BadPid(OsString),
    Usage,
}

/// `arguments` are those after the name of the program.
pub fn parse(arguments: &[OsString]) -> Command {
    match arguments {
        [one] => match one.to_str() {
            Some("version" | "-version" | "--version" | "-v" | "-V") => Command::Version,
            _ => Command::Usage,
        },
        [option, value] => match option.to_str() {
            Some("-p" | "--pid") => match pid(value) {
                Some(pid) => Command::Find(Target::Pid(pid)),
                None => Command::BadPid(value.clone()),
            },
            Some("--cgroup") => Command::Find(Target::Cgroup(value.clone())),
            _ => Command::Usage,
        },
        _ => Command::Usage,
    }
}

fn pid(text: &OsStr) -> Option<i32> {
    let text = text.to_str()?;
    if !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok().filter(|pid| *pid > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(arguments: &[&str]) -> Command {
        let arguments: Vec<OsString> = arguments.iter().map(OsString::from).collect();
        parse(&arguments)
    }

    #[test]
    fn the_forms_that_are_accepted() {
        for option in ["-p", "--pid"] {
            assert_eq!(of(&[option, "42"]), Command::Find(Target::Pid(42)));
        }
        let cgroup = Command::Find(Target::Cgroup("/sys/fs/cgroup/a".into()));
        assert_eq!(of(&["--cgroup", "/sys/fs/cgroup/a"]), cgroup);
        for version in ["version", "-version", "--version", "-v", "-V"] {
            assert_eq!(of(&[version]), Command::Version);
        }
    }

    #[test]
    fn what_is_not_a_pid_or_an_option() {
        for bad in ["0", "-1", "", "12a", " 1", "+1", "99999999999"] {
            assert_eq!(of(&["--pid", bad]), Command::BadPid(bad.into()), "{bad}");
        }
        assert_eq!(of(&[]), Command::Usage);
        assert_eq!(of(&["--help"]), Command::Usage);
        assert_eq!(of(&["--netns", "1"]), Command::Usage);
        assert_eq!(of(&["--pid", "1", "2"]), Command::Usage);
    }
}
