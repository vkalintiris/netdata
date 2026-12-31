// SPDX-License-Identifier: GPL-3.0-or-later
//! Finds the executable of a command. Runs as root, but for `--test` in a copy that is not setuid.

use std::ffi::CString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use nix::unistd::{AccessFlags, access};

use crate::commands::{Command, Programs};
use crate::refusal::Refusal;
use crate::trusted;

/// Takes the place of the PATH of the caller.
pub const DIRECTORIES: [&str; 6] = [
    "/bin",
    "/sbin",
    "/usr/bin",
    "/usr/sbin",
    "/usr/local/bin",
    "/usr/local/sbin",
];

pub fn find(command: &Command) -> Result<CString, Refusal> {
    let path = match command.programs {
        Programs::Trusted(path) => {
            // Checked, then run by its name: nobody but root can put something else there in between.
            trusted::open(path).map_err(|_| Refusal::UntrustedProgram(path))?;
            PathBuf::from(path)
        }
        Programs::InPath(names) => names
            .iter()
            .flat_map(|name| candidates(name))
            .find(|path| path.is_file() && access(path, AccessFlags::X_OK).is_ok())
            .ok_or(Refusal::NotInstalled(names))?,
    };
    CString::new(path.into_os_string().into_vec())
        .map_err(|_| Refusal::Usage("a path with a zero byte"))
}

/// The paths where a program can be. `join()` leaves an absolute name as it is.
fn candidates(name: &str) -> impl Iterator<Item = PathBuf> {
    DIRECTORIES
        .iter()
        .map(move |directory| Path::new(directory).join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let found = find(&command(&["no-such-program", "sh"])).map(|path| path.into_string());
        assert_eq!(found.expect("installed").as_deref(), Ok("/bin/sh"));
    }

    #[test]
    fn absolute_names_are_not_looked_up() {
        assert!(
            candidates("/usr/bin/powermetrics")
                .all(|path| path == Path::new("/usr/bin/powermetrics"))
        );
    }

    #[test]
    fn missing_programs_and_files_that_cannot_run_are_refused() {
        let refusal = find(&command(&["no-such-program", "/etc/passwd", "/usr"]));
        assert_eq!(refusal.expect_err("refused").exit_code(), 4);
    }
}
