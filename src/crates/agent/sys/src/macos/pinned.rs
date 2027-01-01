// SPDX-License-Identifier: GPL-3.0-or-later
//! What is at a path, held so that nobody can exchange it. There is no `O_PATH`, so it depends on what it is:
//! - a directory, a regular file and a link are open, in ways that ask for no data (`O_SEARCH`, `O_EVTONLY`);
//! - a socket cannot be opened, a device would notice it, and who writes to a pipe would take it for a reader. Of these, and
//!   of what may not be opened, the number is kept, and they are used by their name in `/.vol` (see `volfs`).
//!
//! Where neither goes, the call fails. Nothing is ever done by the path.

use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::{fchown, lchown};
use std::path::PathBuf;

use nix::NixPath;
use nix::errno::Errno;
use nix::fcntl::{AT_FDCWD, AtFlags, OFlag, openat};
use nix::sys::stat::{FchmodatFlags, FileStat, Mode, fchmodat, fstat, fstatat};

use super::{acl, files, volfs};

/// How often an entry that changes meanwhile is looked at again.
const TRIES: usize = 5;

/// One file, directory, link, socket or device, whatever happens to its name: what is done is done to exactly that.
///
/// To look at it opens nothing that could wait or that a driver would notice.
#[derive(Debug)]
pub struct Pinned {
    /// `None` for what is known by its number only.
    open: Option<OwnedFd>,
    stat: FileStat,
}

/// How to open something for no more than to hold it. `None` for what must not be opened.
fn flags_for(stat: &FileStat) -> Option<OFlag> {
    let how = match stat.st_mode & libc::S_IFMT {
        // not `O_SYMLINK`, with which this would take a link, too
        libc::S_IFDIR => libc::O_SEARCH | libc::O_NOFOLLOW,
        libc::S_IFREG | libc::S_IFLNK => libc::O_EVTONLY | libc::O_SYMLINK,
        _ => return None,
    };
    let flags = OFlag::O_NONBLOCK | OFlag::O_NOCTTY | OFlag::O_CLOEXEC;
    Some(flags | OFlag::from_bits_retain(how))
}

fn is_same(one: &FileStat, other: &FileStat) -> bool {
    (one.st_dev, one.st_ino) == (other.st_dev, other.st_ino)
}

impl Pinned {
    /// The entry `name` of an open directory. A link is not followed: it is the entry.
    pub fn at<P: ?Sized + NixPath>(dir: impl AsFd, name: &P) -> io::Result<(Self, FileStat)> {
        for _ in 0..TRIES {
            let seen = fstatat(&dir, name, AtFlags::AT_SYMLINK_NOFOLLOW)?;
            let Some(flags) = flags_for(&seen) else {
                return Ok(Self::by_number(seen));
            };
            match openat(&dir, name, flags, Mode::empty()) {
                Ok(open) => {
                    let stat = fstat(&open)?;
                    if is_same(&seen, &stat) {
                        let open = Some(open);
                        return Ok((Self { open, stat }, stat));
                    }
                }
                // this user may not read it, but perhaps use it in another way
                Err(Errno::EACCES | Errno::EPERM) => return Ok(Self::by_number(seen)),
                // it was exchanged since it was looked at
                Err(Errno::ENOENT | Errno::ELOOP | Errno::ENOTDIR | Errno::EOPNOTSUPP) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "it changes while it is looked at",
        ))
    }

    /// The root directory.
    pub fn root() -> io::Result<(Self, FileStat)> {
        Self::at(AT_FDCWD, "/")
    }

    fn by_number(stat: FileStat) -> (Self, FileStat) {
        (Self { open: None, stat }, stat)
    }

    /// Where a link leads.
    pub fn read_link(&self) -> io::Result<PathBuf> {
        match &self.open {
            Some(link) => files::read_link(link),
            None => std::fs::read_link(volfs::path_if_same(&self.stat)?),
        }
    }

    /// Gives it to a user and a group; of a link the link itself.
    pub fn set_owner(&self, uid: u32, gid: u32) -> io::Result<()> {
        match &self.open {
            Some(open) => fchown(open, Some(uid), Some(gid)),
            None => lchown(volfs::path_if_same(&self.stat)?, Some(uid), Some(gid)),
        }
    }

    /// Lets all users connect to a Unix socket.
    pub fn open_to_all(&self) -> io::Result<()> {
        let path = volfs::path_if_same(&self.stat)?;
        let mode = Mode::from_bits_truncate(0o666);
        Ok(fchmodat(
            AT_FDCWD,
            &path,
            mode,
            FchmodatFlags::NoFollowSymlink,
        )?)
    }

    /// Whether its access list gives rights that its mode does not show. Also when that is not known.
    pub fn has_hidden_rights(&self) -> bool {
        self.open.as_ref().is_none_or(acl::gives_rights)
    }

    /// The descriptor of a directory, to go on from there. It can be used to open entries, not to list them.
    pub fn into_directory(self) -> io::Result<OwnedFd> {
        if self.stat.st_mode & libc::S_IFMT != libc::S_IFDIR {
            return Err(Errno::ENOTDIR.into());
        }
        self.open.ok_or_else(|| Errno::EACCES.into())
    }
}
