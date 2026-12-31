// SPDX-License-Identifier: GPL-3.0-or-later
//! What the arguments ask for. They are read before anything else is done.

use std::{
    io::{self, Read},
    time::Duration,
};

use crate::{connections, system, topology};

const TIMEOUT: Duration = Duration::from_secs(60);
/// The most bytes that are read from stdin.
const PAYLOAD_MAX: u64 = 16 * 1024 * 1024;

/// The names that can be tested, with words after them if one likes.
fn functions() -> Vec<&'static str> {
    [&[connections::NAME, topology::NAME], system::TESTED].concat()
}

pub fn usage() -> String {
    let functions = functions().join("|");
    format!(
        "usage: network-viewer.plugin --test <{functions}> [--timeout <seconds>] < payload.json
       only topology:network-connections reads a payload, from stdin"
    )
}

/// What to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Task {
    /// The work of a plugin.
    Collect,
    /// `--test`: answers one Function on stdout.
    Test(Test),
    /// `debug` alone: answers the Functions on stdout.
    Debug,
}

/// What to test.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Test {
    pub name: &'static str,
    pub words: Vec<String>,
    /// None: as long as it takes.
    pub timeout: Option<Duration>,
}

/// Only the arguments of a test can be wrong. The error says what is, and is empty when somebody asks for help.
pub fn parse(arguments: &[String]) -> Result<Task, String> {
    if matches!(arguments, [only] if only == "debug") {
        return Ok(Task::Debug);
    }
    let is_test = |argument: &String| argument == "--test" || argument.starts_with("--test=");
    if !arguments.iter().any(is_test) {
        return Ok(Task::Collect);
    }
    let (mut function, mut timeout) = (None, None);
    let mut arguments = arguments.iter();
    while let Some(argument) = arguments.next() {
        let (option, value) = match argument.split_once('=') {
            Some((option, value)) => (option, Some(value)),
            None => (argument.as_str(), None),
        };
        let slot = match (option, value) {
            ("--test", _) => &mut function,
            ("--timeout", _) => &mut timeout,
            ("--request", _) => {
                return Err(
                    "--request is no longer supported; pass the request payload on stdin".into(),
                );
            }
            ("-h" | "--help", None) => return Err(String::new()),
            _ => {
                return Err(format!(
                    "unsupported network-viewer test option '{argument}'"
                ));
            }
        };
        if slot.is_some() {
            return Err(format!("duplicate {option}"));
        }
        let value = value.or_else(|| arguments.next().map(String::as_str));
        let value = value.filter(|value| !value.is_empty());
        *slot = Some(value.ok_or_else(|| format!("missing value for {option}"))?);
    }

    let function = function.unwrap_or_default();
    let mut words = function.split_whitespace();
    let given = words.next().unwrap_or_default();
    let name = functions().into_iter().find(|name| *name == given);
    let name = name.ok_or_else(|| {
        let known = functions().join("', '");
        format!("unsupported network-viewer test function '{function}' (expected '{known}')")
    })?;
    let timeout = match timeout {
        None => Some(TIMEOUT),
        Some(text) => {
            let seconds = Some(text).filter(|text| text.bytes().all(|byte| byte.is_ascii_digit()));
            let seconds: u64 = seconds
                .and_then(|text| text.parse().ok())
                .ok_or_else(|| format!("invalid value for --timeout '{text}'; expected seconds"))?;
            (seconds != 0).then(|| Duration::from_secs(seconds))
        }
    };
    Ok(Task::Test(Test {
        name,
        words: words.map(str::to_owned).collect(),
        timeout,
    }))
}

/// The payload of the call.
pub fn read_payload(from: impl Read) -> io::Result<Vec<u8>> {
    let mut payload = Vec::new();
    from.take(PAYLOAD_MAX + 1).read_to_end(&mut payload)?;
    if payload.is_empty() {
        return Err(io::Error::other("request payload from stdin is empty"));
    }
    if payload.len() as u64 > PAYLOAD_MAX {
        return Err(io::Error::other(format!(
            "request payload from stdin is too large: max {PAYLOAD_MAX} bytes"
        )));
    }
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(arguments: &[&str]) -> Result<Task, String> {
        let own: Vec<_> = arguments.iter().map(|one| (*one).to_owned()).collect();
        parse(&own)
    }

    fn test(arguments: &[&str]) -> Test {
        match parsed(arguments) {
            Ok(Task::Test(test)) => test,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_test_names_a_function() {
        let given = test(&["--test", "network-connections sockets:aggregated info"]);
        assert_eq!(given.name, "network-connections");
        assert_eq!(given.words, ["sockets:aggregated", "info"]);
        assert_eq!(given.timeout, Some(TIMEOUT));
        let given = test(&["--timeout=5", "--test=topology:network-connections"]);
        assert_eq!(given.timeout, Some(Duration::from_secs(5)));
        let given = test(&["--test", "topology:network-connections", "--timeout", "0"]);
        assert_eq!(given.timeout, None);
    }

    #[test]
    fn debug_is_a_task_only_when_it_is_alone() {
        assert_eq!(parsed(&["debug"]), Ok(Task::Debug));
        // the first is how the daemon starts it
        for arguments in [&["1"][..], &["1", "debug"], &["--help"], &[]] {
            assert_eq!(parsed(arguments), Ok(Task::Collect));
        }
    }

    #[test]
    fn mistakes_are_named() {
        let topology = "--test=topology:network-connections";
        for (arguments, expected) in [
            (&["--test"][..], "missing value for --test"),
            (&["--test="], "missing value for --test"),
            (&[topology, topology], "duplicate --test"),
            (&[topology, "--timeout"], "missing value for --timeout"),
            (
                &[topology, "--timeout=+5"],
                "invalid value for --timeout '+5'",
            ),
            (
                &[topology, "--timeout=1", "--timeout=2"],
                "duplicate --timeout",
            ),
            (
                &[topology, "--request=x"],
                "--request is no longer supported",
            ),
            (
                &[topology, "--other"],
                "unsupported network-viewer test option '--other'",
            ),
            (
                &["--test=dns-queries"],
                "unsupported network-viewer test function 'dns-queries'",
            ),
            (
                &["--test=network-connectionsx"],
                "unsupported network-viewer test function",
            ),
        ] {
            let error = parsed(arguments).unwrap_err();
            assert!(error.starts_with(expected), "{arguments:?}: {error}");
        }
        assert_eq!(parsed(&[topology, "-h"]), Err(String::new()));
    }

    #[test]
    fn a_payload_is_neither_empty_nor_endless() {
        assert_eq!(read_payload(&b"{}"[..]).unwrap(), b"{}");
        assert!(read_payload(&b""[..]).is_err());
        assert!(read_payload(io::repeat(b' ')).is_err());
    }
}
