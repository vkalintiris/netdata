// SPDX-License-Identifier: GPL-3.0-or-later
//! Programs at a fixed path of which nobody but root can change any part.

use std::fs::File;
use std::path::{Component, Path, PathBuf};

use nix::errno::Errno;
use nix::fcntl::{OFlag, open as open_path, openat};
use nix::sys::stat::{FileStat, Mode, SFlag, fstat};
use nix::sys::statfs::fstatfs;

use crate::platform;

#[derive(Debug, PartialEq, Eq)]
pub enum Untrusted {
    Missing,
    Unsafe,
}

/// Opens the file at `path` step by step from the root down. The file and each directory above it must belong to root,
/// be writable by nobody else and be no link. What was checked is what is opened: each step starts from the
/// descriptor of the one before.
pub fn open(path: &str) -> Result<File, Untrusted> {
    // Not to be held up by a pipe or a device that is there instead of the program.
    let flags = OFlag::O_RDONLY | OFlag::O_CLOEXEC | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK;

    let mut parts = Path::new(path).components();
    if parts.next() != Some(Component::RootDir) {
        return Err(Untrusted::Unsafe);
    }
    // The name of what is open. It leads to the same file, since nobody else can change the directories above it.
    let mut place = PathBuf::from("/");
    let mut current = open_path(&place, flags, Mode::empty()).map_err(|_| Untrusted::Unsafe)?;
    let mut status = fstat(&current).map_err(|_| Untrusted::Unsafe)?;
    for part in parts {
        if !is_directory(&status)
            || !only_root_can_change(&status)
            || platform::may_have_hidden_rights(&place)
        {
            return Err(Untrusted::Unsafe);
        }
        let Component::Normal(name) = part else {
            return Err(Untrusted::Unsafe);
        };
        place.push(name);
        current = openat(&current, name, flags, Mode::empty()).map_err(|error| match error {
            Errno::ENOENT => Untrusted::Missing,
            _ => Untrusted::Unsafe,
        })?;
        status = fstat(&current).map_err(|_| Untrusted::Unsafe)?;
        if fstatfs(&current).map_or(true, |filesystem| platform::is_fuse(&filesystem)) {
            return Err(Untrusted::Unsafe);
        }
    }

    if only_root_can_change(&status)
        && !platform::may_have_hidden_rights(&place)
        && is_plain_program(&status)
    {
        Ok(File::from(current))
    } else {
        Err(Untrusted::Unsafe)
    }
}

fn mode_of(status: &FileStat) -> Mode {
    Mode::from_bits_truncate(status.st_mode)
}

fn is_of_type(status: &FileStat, kind: SFlag) -> bool {
    status.st_mode & SFlag::S_IFMT.bits() == kind.bits()
}

fn is_directory(status: &FileStat) -> bool {
    is_of_type(status, SFlag::S_IFDIR)
}

fn only_root_can_change(status: &FileStat) -> bool {
    status.st_uid == 0 && !mode_of(status).intersects(Mode::S_IWGRP | Mode::S_IWOTH)
}

/// A regular file that root may execute and that does not change who runs it.
fn is_plain_program(status: &FileStat) -> bool {
    let mode = mode_of(status);
    is_of_type(status, SFlag::S_IFREG)
        && mode.contains(Mode::S_IXUSR)
        && !mode.intersects(Mode::S_ISUID | Mode::S_ISGID)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(kind: SFlag, mode: u32, owner: u32) -> FileStat {
        let mut status = fstat(File::open("/").expect("the root directory")).expect("its status");
        status.st_mode = kind.bits() | mode as nix::sys::stat::mode_t;
        status.st_uid = owner;
        status
    }

    #[test]
    fn only_files_of_root_that_others_cannot_write_are_trusted() {
        let trusted = |mode, owner| only_root_can_change(&status(SFlag::S_IFREG, mode, owner));
        assert!(trusted(0o755, 0));
        assert!(!trusted(0o775, 0));
        assert!(!trusted(0o757, 0));
        assert!(!trusted(0o755, 1000));
    }

    #[test]
    fn a_program_is_a_plain_executable_file() {
        let plain = |kind, mode| is_plain_program(&status(kind, mode, 0));
        assert!(plain(SFlag::S_IFREG, 0o755));
        assert!(!plain(SFlag::S_IFREG, 0o644));
        assert!(!plain(SFlag::S_IFREG, 0o4755));
        assert!(!plain(SFlag::S_IFREG, 0o2755));
        assert!(!plain(SFlag::S_IFDIR, 0o755));
    }

    #[test]
    fn links_relative_paths_and_foreign_directories_are_refused() {
        assert_eq!(open("usr/bin/env").err(), Some(Untrusted::Unsafe));
        assert_eq!(open("/usr/../usr/bin/env").err(), Some(Untrusted::Unsafe));
        assert_eq!(
            open("/usr/no-such-directory/x").err(),
            Some(Untrusted::Missing)
        );
        assert_eq!(open("/tmp/x").err(), Some(Untrusted::Unsafe));
        assert_eq!(open("/").err(), Some(Untrusted::Unsafe));
        // Other systems mount no /proc by default.
        #[cfg(target_os = "linux")]
        assert_eq!(open("/proc/self/exe").err(), Some(Untrusted::Unsafe));
    }
}
