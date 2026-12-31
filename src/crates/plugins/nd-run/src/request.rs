// SPDX-License-Identifier: GPL-3.0-or-later
//! What the arguments ask for. Only the first one can be an option; from the command on nothing is interpreted.

use std::ffi::{CString, OsStr, OsString};
use std::os::fd::RawFd;
use std::os::unix::ffi::OsStrExt;

use crate::file_reader::FileRequest;
use crate::identity::{FALLBACK_USER, NETDATA_USER};

#[derive(Debug, PartialEq)]
pub struct Request {
    pub action: Action,
    /// The program and its arguments; empty for the file reader.
    pub command: Vec<CString>,
}

#[derive(Debug, PartialEq)]
pub enum Action {
    Command { preserve_environment: bool },
    ReadFile(FileRequest),
    Supervise(TreeProtocol),
}

/// The descriptors through which a supervisor speaks with its caller.
#[derive(Debug, PartialEq)]
pub struct TreeProtocol {
    pub control: RawFd,
    pub status: RawFd,
    pub completion: Option<Completion>,
}

/// Where the end of the tree is recorded for a caller that may be gone by then.
#[derive(Debug, PartialEq)]
pub struct Completion {
    pub directory: RawFd,
    /// 64 hexadecimal digits that name this run.
    pub id: String,
}

impl Request {
    /// `arguments` are those after the name of this program. The messages name no argument: it could be a secret.
    pub fn parse(arguments: &[OsString]) -> Result<Self, String> {
        let (first, rest) = arguments.split_first().ok_or("a command is required")?;
        match first.to_str() {
            Some("--file-reader") => Ok(Self {
                action: Action::ReadFile(FileRequest::parse(rest).ok_or(
                    "usage: --file-reader read regular|stream <limit> <path>, or --file-reader stat <path>",
                )?),
                command: Vec::new(),
            }),
            Some("--preserve-env") => Ok(Self {
                action: Action::Command {
                    preserve_environment: true,
                },
                command: command_after_dashes(rest)
                    .ok_or("usage: nd-run --preserve-env -- command [args...]")?,
            }),
            Some("--supervise-tree") => parse_supervision(rest),
            _ => Ok(Self {
                action: Action::Command {
                    preserve_environment: false,
                },
                command: c_strings(arguments).ok_or("an argument contains a zero byte")?,
            }),
        }
    }
}

fn parse_supervision(arguments: &[OsString]) -> Result<Request, String> {
    if !cfg!(target_os = "linux") {
        return Err("tree supervision is supported only on Linux".into());
    }
    let [control, status, rest @ ..] = arguments else {
        return Err("tree supervision requires protocol descriptors and a command".into());
    };
    let (completion, rest) = match rest {
        [option, directory, id, rest @ ..] if option == "--completion" => {
            let completion = Completion {
                directory: descriptor(directory)?,
                id: id
                    .to_str()
                    .filter(|id| is_completion_id(id))
                    .ok_or("invalid tree completion id")?
                    .into(),
            };
            (Some(completion), rest)
        }
        rest => (None, rest),
    };
    Ok(Request {
        action: Action::Supervise(TreeProtocol {
            control: descriptor(control)?,
            status: descriptor(status)?,
            completion,
        }),
        command: command_after_dashes(rest).ok_or("tree supervision requires -- before command")?,
    })
}

/// The number of a descriptor above stderr.
fn descriptor(text: &OsStr) -> Result<RawFd, String> {
    text.to_str()
        .and_then(|text| text.parse().ok())
        .filter(|fd| *fd > 2)
        .ok_or_else(|| "tree protocol descriptors must be integers greater than 2".into())
}

fn is_completion_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn command_after_dashes(arguments: &[OsString]) -> Option<Vec<CString>> {
    match arguments.split_first()? {
        (dashes, command) if dashes == "--" && !command.is_empty() => c_strings(command),
        _ => None,
    }
}

fn c_strings(arguments: &[OsString]) -> Option<Vec<CString>> {
    arguments
        .iter()
        .map(|argument| CString::new(argument.as_bytes()).ok())
        .collect()
}

pub fn help() -> String {
    let capabilities = if cfg!(target_os = "linux") {
        "\nRegardless of whether it switched users, all capabilities will be dropped.\n"
    } else {
        ""
    };
    format!(
        "
nd-run

Copyright 2025-2026 Netdata Inc.

A helper to run a command as an unprivileged user without any extra privileges

Usage: nd-run command [args...]
       nd-run --preserve-env -- command [args...]
       nd-run --supervise-tree <control-fd> <status-fd> [--completion <directory-fd> <id>] -- command [args...] (Linux)

The default is a minimal environment. --preserve-env retains inherited application variables
for trusted commands, but USER, LOGNAME, HOME, SHELL and LC_ALL remain helper-controlled.
TMPDIR is inherited when set, otherwise it defaults to /tmp. Privilege dropping is unchanged.
The -- delimiter is required after --preserve-env.

Defaults to running the command as '{NETDATA_USER}', but will fall back to '{FALLBACK_USER}' if '{NETDATA_USER}' is not found on the system.

If it's not possible to switch users, the command will run as the current user instead.
{capabilities}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(arguments: &[&str]) -> Result<Request, String> {
        let arguments: Vec<OsString> = arguments.iter().map(OsString::from).collect();
        Request::parse(&arguments)
    }

    fn command(words: &[&str]) -> Vec<CString> {
        words
            .iter()
            .map(|word| CString::new(*word).expect("no zero byte"))
            .collect()
    }

    #[test]
    fn a_command_is_taken_as_it_is() {
        for words in [
            &["ls", "--preserve-env", "--", ""][..],
            &["--"],
            &["--unknown", "x"],
            &[""],
        ] {
            let request = parse(words).expect("a command");
            assert_eq!(
                request.action,
                Action::Command {
                    preserve_environment: false
                }
            );
            assert_eq!(request.command, command(words));
        }
    }

    #[test]
    fn preserving_the_environment_needs_the_delimiter() {
        let request = parse(&["--preserve-env", "--", "ls", "--"]).expect("a command");
        assert_eq!(
            request.action,
            Action::Command {
                preserve_environment: true
            }
        );
        assert_eq!(request.command, command(&["ls", "--"]));
        for bad in [
            &["--preserve-env"][..],
            &["--preserve-env", "--"],
            &["--preserve-env", "ls", "x"],
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn supervision_names_its_descriptors() {
        let id = "0f".repeat(32);
        let request = parse(&[
            "--supervise-tree",
            "3",
            "4",
            "--completion",
            "5",
            &id,
            "--",
            "ls",
        ]);
        let request = request.expect("a request");
        assert_eq!(request.command, command(&["ls"]));
        assert_eq!(
            request.action,
            Action::Supervise(TreeProtocol {
                control: 3,
                status: 4,
                completion: Some(Completion {
                    directory: 5,
                    id: id.clone()
                }),
            })
        );
        for bad in [
            &["--supervise-tree"][..],
            &["--supervise-tree", "3", "4", "--"],
            &["--supervise-tree", "3", "4", "ls"],
            &["--supervise-tree", "2", "4", "--", "ls"],
            &["--supervise-tree", "3", "x", "--", "ls"],
            &["--supervise-tree", "3", "99999999999", "--", "ls"],
            &[
                "--supervise-tree",
                "3",
                "4",
                "--completion",
                "5",
                "--",
                "ls",
            ],
            &[
                "--supervise-tree",
                "3",
                "4",
                "--completion",
                "5",
                "0F",
                "--",
                "ls",
            ],
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }
}
