// SPDX-License-Identifier: GPL-3.0-or-later
//! Why `ndsudo` does not run a command: the message for stderr and the exit code.
//!
//! The troubleshooting parts of the documentation of the Go collectors quote these messages, and users search for them.

use std::fmt;
use std::io;
use std::path::PathBuf;

use nix::errno::Errno;

use crate::trusted::Why;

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
    /// The program is installed at `path`, but others than root could change it, because of `place` on the way to it.
    ChangeableProgram {
        names: &'static [&'static str],
        path: PathBuf,
        place: PathBuf,
        why: Why,
    },
    /// The same for the Java helper, or there is none.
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
            Self::NotInstalled(_) | Self::ChangeableProgram { .. } => 4,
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
            Self::ChangeableProgram {
                names,
                path,
                place,
                why,
            } => write!(
                f,
                "{} : not available in PATH. '{}' is there, but it is not run as root: '{}' {why}. The program, and every \
                 directory and link on the way to it, must belong to root, be writable by nobody else, and have no \
                 access control list. Install it from a package whose files belong to root. Do not copy it or change its \
                 owner: it may still load libraries that a user can change.",
                names.join(" "),
                path.display(),
                place.display(),
            ),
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
        // The same words first, then what a user can do something about.
        let refused = Refusal::ChangeableProgram {
            names: &["smartctl"],
            path: "/opt/homebrew/bin/smartctl".into(),
            place: "/opt/homebrew".into(),
            why: Why::Owner(501),
        };
        assert_eq!(
            refused.to_string(),
            "smartctl : not available in PATH. '/opt/homebrew/bin/smartctl' is there, but it is not run as root: \
             '/opt/homebrew' belongs to the user with id 501, not to root. The program, and every directory and link \
             on the way to it, must belong to root, be writable by nobody else, and have no access control list. \
             Install it from a package whose files belong to root. Do not copy it or change its owner: it may still \
             load libraries that a user can change."
        );
    }
}
