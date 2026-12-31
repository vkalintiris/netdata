// SPDX-License-Identifier: GPL-3.0-or-later
//! Which executable is started as the reader.
//!
//! The reader is handed open files of other users. An installed one is therefore only started if
//! nobody but root can have put it there: every directory on its path and the file belong to
//! root and are not writable by others, and the file grants no identity or capability of its own.

use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use rustix::fs::{FileType, Mode, OFlags, fgetxattr, fstat, openat};
use rustix::io::Errno;

#[derive(Clone, Debug)]
pub enum ReaderProgram {
    /// An installed program, checked before every start.
    Installed(PathBuf),
    /// A program of a build tree, for tests and development. Refused to a process with rights
    /// that its user does not have.
    Unchecked(PathBuf),
}

impl ReaderProgram {
    /// The installed reader in the directory of the running program.
    pub fn beside_this_program() -> io::Result<ReaderProgram> {
        let this = std::env::current_exe()?;
        Ok(ReaderProgram::Installed(
            this.with_file_name(crate::READER_NAME),
        ))
    }

    /// The command to start it. The descriptor, if any, must stay open until it is started: the
    /// command runs the very file that was checked.
    pub(crate) fn command(&self) -> io::Result<(Command, Option<OwnedFd>)> {
        Ok(match self {
            ReaderProgram::Installed(path) => {
                let file = open_trusted(path)?;
                let pinned = format!("/proc/self/fd/{}", file.as_raw_fd());
                let mut command = Command::new(pinned);
                command.arg0(crate::READER_NAME);
                (command, Some(file))
            }
            ReaderProgram::Unchecked(path) => {
                if has_extra_rights()? {
                    return Err(refused(
                        "a privileged process runs only an installed reader",
                    ));
                }
                (Command::new(path), None)
            }
        })
    }
}

fn refused(why: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, why)
}

/// Whether this process may do more than the user who started it.
fn has_extra_rights() -> io::Result<bool> {
    let sets = rustix::thread::capabilities(None)?;
    Ok(extra_rights(
        rustix::process::getuid() != rustix::process::geteuid(),
        rustix::process::getgid() != rustix::process::getegid(),
        !sets.permitted.is_empty() || !sets.effective.is_empty(),
    ))
}

fn extra_rights(other_user: bool, other_group: bool, capabilities: bool) -> bool {
    other_user || other_group || capabilities
}

fn open_trusted(path: &Path) -> io::Result<OwnedFd> {
    let mut components = path.components();
    if components.next() != Some(Component::RootDir) {
        return Err(refused("the path of the reader is not absolute"));
    }
    let directory = OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut at = rustix::fs::open("/", directory, Mode::empty())?;
    let mut components = components.peekable();
    loop {
        let stat = fstat(&at)?;
        if stat.st_uid != 0 || stat.st_mode & 0o022 != 0 {
            return Err(refused("the reader can be replaced by others than root"));
        }
        let Some(component) = components.next() else {
            break;
        };
        let Component::Normal(name) = component else {
            return Err(refused("the path of the reader is not plain"));
        };
        let flags = match components.peek() {
            Some(_) => directory,
            None => OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        };
        at = openat(&at, name, flags, Mode::empty())?;
    }

    let stat = fstat(&at)?;
    let plain = FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
        && stat.st_mode & 0o6000 == 0;
    let mut none: [u8; 0] = [];
    let capabilities = fgetxattr(&at, "security.capability", &mut none);
    if !plain || !matches!(capabilities, Err(Errno::NODATA | Errno::NOTSUP)) {
        return Err(refused("the reader is not an ordinary program"));
    }
    Ok(at)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_extra_right_counts() {
        assert!(!extra_rights(false, false, false));
        assert!(extra_rights(true, false, false));
        assert!(extra_rights(false, true, false));
        assert!(extra_rights(false, false, true));
    }

    #[test]
    fn the_checked_file_is_what_runs() {
        // a program of the system: of root, below directories of root
        let program = ReaderProgram::Installed("/usr/bin/true".into());
        // where it is a link, there is nothing to try
        if let Ok((mut command, _pinned)) = program.command() {
            assert!(command.status().unwrap().success());
        }
    }

    #[test]
    fn only_a_file_of_root_below_directories_of_root() {
        assert!(open_trusted(Path::new("relative")).is_err());
        assert!(open_trusted(Path::new("/bin/../bin/true")).is_err());
        let own = tempfile::NamedTempFile::new().unwrap();
        // /tmp is writable by everyone, and the file is ours
        assert!(open_trusted(own.path()).is_err());
    }
}
