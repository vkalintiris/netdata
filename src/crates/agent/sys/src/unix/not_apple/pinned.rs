// SPDX-License-Identifier: GPL-3.0-or-later
//! What is at a path, held by a descriptor that was opened with `O_PATH`.

use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::path::PathBuf;

use nix::NixPath;
use nix::errno::Errno;
use nix::fcntl::{AT_FDCWD, AtFlags, OFlag, openat, readlinkat};
use nix::sys::stat::{FileStat, Mode, fstat};
use nix::unistd::{Gid, Uid, fchownat};

/// One file, directory, link, socket or device, whatever happens to its name: what is done is done to exactly that.
///
/// To look at it opens nothing that could wait or that a driver would notice.
#[derive(Debug)]
pub struct Pinned {
    open: OwnedFd,
    is_directory: bool,
}

impl Pinned {
    /// The entry `name` of an open directory. A link is not followed: it is the entry.
    pub fn at<P: ?Sized + NixPath>(dir: impl AsFd, name: &P) -> io::Result<(Self, FileStat)> {
        Self::open(dir, name, OFlag::O_NOFOLLOW)
    }

    /// The root directory.
    pub fn root() -> io::Result<(Self, FileStat)> {
        Self::open(AT_FDCWD, "/", OFlag::O_DIRECTORY)
    }

    fn open<P: ?Sized + NixPath>(
        dir: impl AsFd,
        name: &P,
        more: OFlag,
    ) -> io::Result<(Self, FileStat)> {
        let flags = OFlag::O_PATH | OFlag::O_CLOEXEC | more;
        let found = openat(dir, name, flags, Mode::empty())?;
        let stat = fstat(&found)?;
        let is_directory = stat.st_mode & libc::S_IFMT == libc::S_IFDIR;
        let pinned = Self {
            open: found,
            is_directory,
        };
        Ok((pinned, stat))
    }

    /// Where a link leads.
    pub fn read_link(&self) -> io::Result<PathBuf> {
        Ok(readlinkat(&self.open, "")?.into())
    }

    /// Gives it to a user and a group; of a link the link itself.
    pub fn set_owner(&self, uid: u32, gid: u32) -> io::Result<()> {
        let (uid, gid) = (Uid::from_raw(uid), Gid::from_raw(gid));
        let flags = AtFlags::AT_EMPTY_PATH;
        Ok(fchownat(&self.open, c"", Some(uid), Some(gid), flags)?)
    }

    /// Lets all users connect to a Unix socket.
    pub fn open_to_all(&self) -> io::Result<()> {
        crate::system::open_socket_to_all(&self.open)
    }

    /// Whether its access list gives rights that its mode does not show. Linux shows them in the mode. FreeBSD can have such
    /// lists on ZFS, which nobody looks at here.
    pub fn has_hidden_rights(&self) -> bool {
        false
    }

    /// The descriptor of a directory, to go on from there. It can be used to open entries, not to list them.
    pub fn into_directory(self) -> io::Result<OwnedFd> {
        match self.is_directory {
            true => Ok(self.open),
            false => Err(Errno::ENOTDIR.into()),
        }
    }
}
