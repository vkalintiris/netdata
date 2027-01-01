// SPDX-License-Identifier: GPL-3.0-or-later
//! How Windows names programs and files.

use std::{io, path::Path};

use nd_text::split::Delimiters;

/// Names of processes that only start others. What they start is grouped by its own name, and not with them.
pub const MANAGERS: &[&str] = &[
    "wininit", "services", "explorer", "System", // the parent of all plugins
    "netdata",
];

/// Ends of the names of files that are not shown.
pub const EXTENSIONS: &[&[u8]] = &[b".exe", b".sh", b".py", b".pl", b".js"];
/// How a command line is taken apart.
pub const DELIMITERS: Delimiters = Delimiters::WindowsPaths;

/// Whether a name was surely not cut, so that there is no need to look for the rest.
pub fn is_whole(_name: &[u8]) -> bool {
    false
}

/// Whether a program is in directories with its own name.
pub const IS_IN_BUNDLE: bool = false;

pub fn read(path: &Path, most: u64) -> io::Result<String> {
    nd_files::read_users_text(path, most)
}

/// Whether an argument can be the path of a file, which then does not depend on the directory of the process.
pub fn is_path(word: &[u8]) -> bool {
    match word {
        [drive, b':', separator, _, ..] => drive.is_ascii_alphabetic() && separates(*separator),
        [first, second, _, ..] => separates(*first) && separates(*second),
        _ => false,
    }
}

pub fn separates(byte: u8) -> bool {
    matches!(byte, b'/' | b'\\')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Identity, Patterns, identity::INTERPRETERS};

    #[test]
    fn only_whole_paths_are_looked_for() {
        for path in [r"C:\a", "d:/a", r"\\server\share\a", "//server/share/a"] {
            assert!(is_path(path.as_bytes()), "{path}");
        }
        for word in ["/c", "C:", r"C:\", r"a\b", r"\a", "http://x", ""] {
            assert!(!is_path(word.as_bytes()), "{word}");
        }
    }

    #[test]
    fn names_come_from_command_lines() {
        let interpreters = Patterns::from_iter(INTERPRETERS.iter().copied());
        let name = |command: &str, line: &str| {
            let exists = |path: &[u8]| path.ends_with(b".py") || path.ends_with(b".sh");
            let identity =
                Identity::new(command.as_bytes(), line.as_bytes(), &interpreters, exists);
            String::from(identity.name)
        };
        assert_eq!(
            name(
                "nvcontainer",
                r#""C:\Program Files\NVIDIA\nvcontainer.exe" -s x"#
            ),
            "nvcontainer"
        );
        assert_eq!(
            name(
                "python",
                r#"python.exe -u "C:\my tools\sync.py" --dir C:\x\"#
            ),
            "sync"
        );
        assert_eq!(name("bash", "bash //server/share/run.sh"), "run");
        assert_eq!(name("bash", "bash -c ls"), "bash");
        assert_eq!(name("System", ""), "System");
    }
}
