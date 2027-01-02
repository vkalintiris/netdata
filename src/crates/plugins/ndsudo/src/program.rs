// SPDX-License-Identifier: GPL-3.0-or-later
//! Finds the executable of a command. Runs as root, but for `--test` in a copy that is not setuid.

use std::ffi::CString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use nix::unistd::{AccessFlags, access};

use crate::commands::{Command, Programs};
use crate::platform;
use crate::refusal::Refusal;
use crate::trusted::{self, Origin, Untrusted};

/// Takes the place of the PATH of the caller.
pub const DIRECTORIES: &[&str] = &[
    "/bin",
    "/sbin",
    "/usr/bin",
    "/usr/sbin",
    "/usr/local/bin",
    "/usr/local/sbin",
    // those of MacPorts, whose files belong to root
    #[cfg(target_os = "macos")]
    "/opt/local/bin",
    #[cfg(target_os = "macos")]
    "/opt/local/sbin",
    // Homebrew's. What is there usually belongs to a user and is refused, but then with the reason.
    #[cfg(target_os = "macos")]
    "/opt/homebrew/bin",
    #[cfg(target_os = "macos")]
    "/opt/homebrew/sbin",
];

#[derive(Debug)]
pub struct Program {
    /// Where it was found. The program gets this as its name.
    pub name: CString,
    /// What is executed: the same place, without links if they were checked.
    pub file: CString,
}

impl Program {
    fn new(name: PathBuf, file: PathBuf) -> Result<Self, Refusal> {
        let text = |path: PathBuf| {
            CString::new(path.into_os_string().into_vec())
                .map_err(|_| Refusal::Usage("a path with a zero byte"))
        };
        Ok(Self {
            name: text(name)?,
            file: text(file)?,
        })
    }
}

pub fn find(command: &Command) -> Result<Program, Refusal> {
    match command.programs {
        Programs::Trusted(path) => {
            // Checked, then run by its name: nobody but root can put something else there in between.
            trusted::open(Path::new(path), Origin::Build).map_err(|_| Refusal::UntrustedProgram)?;
            Program::new(path.into(), path.into())
        }
        Programs::InPath(names) => find_in(DIRECTORIES, names, platform::ONLY_TRUSTED_PROGRAMS),
    }
}

/// The first that can run. With `only_trusted`, the first that nobody but root can change either; if there are only
/// others, the refusal tells about the first of them.
fn find_in(
    directories: &[&str],
    names: &'static [&'static str],
    only_trusted: bool,
) -> Result<Program, Refusal> {
    let mut refused = None;
    let candidates = names.iter().flat_map(|name| {
        let directories = directories.iter();
        directories.map(move |directory| Path::new(directory).join(name))
    });
    for path in candidates {
        if !path.is_file() || access(&path, AccessFlags::X_OK).is_err() {
            continue;
        }
        if !only_trusted {
            return Program::new(path.clone(), path);
        }
        match trusted::open_installed(&path) {
            Ok(program) => return Program::new(path, program.path),
            Err(Untrusted::Missing) => {} // Removed meanwhile.
            Err(Untrusted::Unsafe(place, why)) => {
                refused.get_or_insert(Refusal::ChangeableProgram {
                    names,
                    path,
                    place,
                    why,
                });
            }
        }
    }
    Err(refused.unwrap_or(Refusal::NotInstalled(names)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn command(names: &'static [&'static str]) -> Command {
        Command {
            name: "test",
            programs: Programs::InPath(names),
            template: "x",
            rules: &[],
        }
    }

    #[test]
    fn the_first_name_that_is_installed_is_taken() {
        let found = find(&command(&["no-such-program", "sh"])).expect("installed");
        assert_eq!(found.name.as_c_str(), c"/bin/sh");
        assert_eq!(found.file.as_c_str(), c"/bin/sh");
    }

    #[test]
    fn missing_programs_and_files_that_cannot_run_are_refused() {
        let refusal = find(&command(&["no-such-program", "../etc/passwd", "../usr"]));
        assert_eq!(refusal.expect_err("refused").exit_code(), 4);
    }

    #[test]
    fn a_program_of_a_user_is_refused_with_the_reason() {
        if !nd_test::has("user other than root", !nix::unistd::getuid().is_root()) {
            return;
        }
        let directory = tempfile::tempdir().expect("a directory");
        let program = directory.path().join("sh");
        fs::write(&program, "#!/bin/sh\n").expect("a file");
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).expect("a mode");
        let own = directory.path().to_str().expect("text");

        // As on the systems where the directories are known to be those of root.
        let found = find_in(&[own], &["sh"], false).expect("found");
        assert_eq!(found.file.as_bytes(), format!("{own}/sh").as_bytes());

        let refusal = find_in(&[own], &["sh"], true).expect_err("refused");
        assert_eq!(refusal.exit_code(), 4);
        let text = refusal.to_string();
        assert!(text.starts_with("sh : not available in PATH. "), "{text}");
        assert!(text.contains(&format!("{own}/sh")), "{text}");

        // A link of the user to a good program does not help.
        fs::remove_file(&program).expect("removed");
        symlink("/bin/sh", &program).expect("a link");
        assert!(find_in(&[own], &["sh"], true).is_err());
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn a_good_program_behind_a_refused_one_is_taken() {
        let directory = tempfile::tempdir().expect("a directory");
        let own = directory.path().to_str().expect("text");
        symlink("/bin/sh", directory.path().join("sh")).expect("a link");
        let found = find_in(&[own, "/bin"], &["sh"], true).expect("the second");
        assert_eq!(found.file.as_c_str(), c"/bin/sh");
    }
}
