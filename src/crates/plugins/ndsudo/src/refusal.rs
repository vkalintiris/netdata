// SPDX-License-Identifier: GPL-3.0-or-later
//! Why `ndsudo` does not run a command: the message for stderr and the exit code.
//!
//! The troubleshooting parts of the documentation of the Go collectors quote these messages, and users search for them.

use std::fmt;
use std::io;

use nix::errno::Errno;

/// The exit code of a bug.
pub const INTERNAL_ERROR: u8 = 9;

#[derive(Debug)]
pub enum Refusal {
    Usage(&'static str),
    /// An argument, by its place on the command line, with a byte that is not allowed.
    Characters {
        number: usize,
        byte: u8,
    },
    /// An argument that the command does not take, or a value that the rule of its variable does not allow.
    Arguments(String),
    UnknownCommand(String),
    /// The names under which the program was looked for.
    NotInstalled(&'static [&'static str]),
    /// A program that others than root could change.
    UntrustedProgram,
    /// The template of the command cannot be filled.
    Unsatisfied(String),
    Execute(Errno),
    Privileges(Errno),
    /// What could not be done before the start of the command.
    Setup(&'static str, io::Error),
}

impl Refusal {
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Usage(_) => 1,
            Self::Characters { .. } | Self::Arguments(_) | Self::UntrustedProgram => 2,
            Self::UnknownCommand(_) => 3,
            Self::NotInstalled(_) => 4,
            Self::Unsatisfied(_) => 5,
            Self::Execute(_) => 6,
            Self::Privileges(_) => 7,
            Self::Setup(..) => 8,
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(what) => write!(f, "ndsudo: {what}"),
            Self::Characters { number, byte } => {
                write!(
                    f,
                    "invalid characters in parameters: command line argument No {number} includes invalid character "
                )?;
                // No control characters to a terminal or a log.
                match byte {
                    b' '..=b'~' => write!(f, "'{}'", char::from(*byte)),
                    _ => write!(f, "'\\x{byte:02x}'"),
                }
            }
            Self::Arguments(why) => write!(f, "invalid command parameters: {why}"),
            Self::UnknownCommand(name) => write!(f, "command not recognized: {name}"),
            Self::NotInstalled(names) => write!(f, "{} : not available in PATH.", names.join(" ")),
            Self::UntrustedProgram => {
                write!(
                    f,
                    "invalid command parameters: missing or untrusted Java helper"
                )
            }
            Self::Unsatisfied(why) => write!(f, "command line parameters are not satisfied: {why}"),
            Self::Execute(error) => {
                write!(f, "ndsudo: cannot execute the command: {}", error.desc())
            }
            Self::Privileges(error) => write!(
                f,
                "ndsudo: failed to acquire root privileges (is the binary setuid-root?): {}",
                error.desc()
            ),
            Self::Setup(what, error) => write!(f, "ndsudo: failed to {what}: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_program_is_told_as_the_documentation_quotes_it() {
        let message = |names| Refusal::NotInstalled(names).to_string();
        assert_eq!(message(&["nvme"]), "nvme : not available in PATH.");
        assert_eq!(
            message(&["megacli", "MegaCli", "MegaCli64"]),
            "megacli MegaCli MegaCli64 : not available in PATH."
        );
    }
}
