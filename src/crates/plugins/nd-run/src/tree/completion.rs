// SPDX-License-Identifier: GPL-3.0-or-later
//! The record, in files, that a tree has ended. A caller that was restarted can learn from it whether it may release
//! what the command used.
//!
//! The caller makes the directory (mode 0700) for one run, with two files (mode 0600) that it has written to the
//! disk: an empty `publication.lock`, and `pending` with the line `NDTREE1 pending <id>`. The supervisor adds:
//!
//! 1. `started`, before the command: this record cannot be used for a second run, not even after the supervisor died.
//! 2. `complete` with `NDTREE1 drained <id>`, after the last descendant. It appears as a whole or not at all.
//!
//! The supervisor holds the lock from the start until it is done with the directory. So a reader needs both, the lock
//! and `complete`. Each step reaches the disk before the next.

use std::fs::File;
use std::io::{self, Error, ErrorKind, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::MetadataExt;

use exec_helpers::sys::inherited_descriptor;
use nix::errno::Errno;
use nix::fcntl::{AtFlags, FcntlArg, FdFlag, OFlag, fcntl, openat};
use nix::sys::stat::{Mode, fstatat};
use nix::unistd::{UnlinkatFlags, geteuid, linkat, unlinkat};

use crate::request::Completion;

/// A record that was claimed for this run.
pub struct Record {
    directory: File,
    lock: File,
    id: String,
}

impl Record {
    /// Checks that the directory was made for this run and for no other, and claims it. May wait for a reader that
    /// holds the lock.
    pub fn claim(completion: &Completion) -> io::Result<Self> {
        let directory = File::from(inherited_descriptor(completion.directory)?);
        fcntl(&directory, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))?;
        let metadata = directory.metadata()?;
        if !metadata.is_dir() || !is_private(&metadata, 0o700) {
            return Err(refused("the directory is not private"));
        }
        let lock = open_private(&directory, "publication.lock", OFlag::O_RDWR)?;

        for name in ["complete", "complete.pending", "started"] {
            match fstatat(&directory, name, AtFlags::AT_SYMLINK_NOFOLLOW) {
                Err(Errno::ENOENT) => {}
                Ok(_) => return Err(refused("it was used before")),
                Err(error) => return Err(error.into()),
            }
        }

        let expected = format!("NDTREE1 pending {}\n", completion.id);
        let mut pending = Vec::new();
        // One byte more than expected, to see that nothing follows.
        open_private(&directory, "pending", OFlag::O_RDONLY)?
            .take(expected.len() as u64 + 1)
            .read_to_end(&mut pending)?;
        if pending != expected.as_bytes() {
            return Err(refused("it is pending for another run"));
        }

        create(&directory, "started")?.sync_all()?;
        directory.sync_all()?;
        while let Err(error) = lock.lock() {
            if error.kind() != ErrorKind::Interrupted {
                return Err(error);
            }
        }
        Ok(Self {
            directory,
            lock,
            id: completion.id.clone(),
        })
    }

    /// The descriptors that the command must not get.
    pub fn descriptors(&self) -> [BorrowedFd<'_>; 2] {
        [self.directory.as_fd(), self.lock.as_fd()]
    }

    /// Records that nothing of the tree is left, and releases the lock. The directory is not touched after that.
    pub fn publish(self) -> io::Result<()> {
        let mut file = create(&self.directory, "complete.pending")?;
        file.write_all(format!("NDTREE1 drained {}\n", self.id).as_bytes())?;
        file.sync_all()?;
        // A link, not a rename: that would replace a file that is there.
        linkat(
            &self.directory,
            "complete.pending",
            &self.directory,
            "complete",
            AtFlags::empty(),
        )?;
        unlinkat(
            &self.directory,
            "complete.pending",
            UnlinkatFlags::NoRemoveDir,
        )?;
        self.directory.sync_all()
    }
}

fn refused(why: &'static str) -> Error {
    Error::new(ErrorKind::InvalidData, why)
}

fn is_private(metadata: &std::fs::Metadata, mode: u32) -> bool {
    metadata.uid() == geteuid().as_raw() && metadata.mode() & 0o777 == mode
}

fn open_private(directory: &File, name: &str, access: OFlag) -> io::Result<File> {
    // Not to be held up by a pipe that has the name of the file.
    let flags = access | OFlag::O_NONBLOCK | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    let file = File::from(openat(directory, name, flags, Mode::empty())?);
    let metadata = file.metadata()?;
    if metadata.is_file() && metadata.nlink() == 1 && is_private(&metadata, 0o600) {
        Ok(file)
    } else {
        Err(refused("one of its files is not private"))
    }
}

fn create(directory: &File, name: &str) -> io::Result<File> {
    let flags =
        OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    let mode = Mode::S_IRUSR | Mode::S_IWUSR;
    Ok(File::from(openat(directory, name, flags, mode)?))
}
