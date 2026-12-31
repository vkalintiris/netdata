// SPDX-License-Identifier: GPL-3.0-or-later
//! Access to `/proc`, by default the one of this host.
//!
//! `local-listeners` runs as root for users who are not, and they choose the prefix. So the directory is opened once, it is
//! checked that the kernel made it, and everything is read relative to it: nobody can put other files there in between.

use std::fs::File;
use std::io::{self, Read};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use nix::dir::Dir;
use nix::fcntl::{OFlag, open, openat, readlinkat};
use nix::sys::stat::Mode;
use nix::sys::statfs::{PROC_SUPER_MAGIC, fstatfs};

use crate::Error;

pub struct ProcFs(OwnedFd);

impl ProcFs {
    pub fn open(host_prefix: &Path) -> Result<Self, Error> {
        let mut path = PathBuf::from(host_prefix);
        // not `join`, which would drop the prefix
        path.as_mut_os_string().push("/proc");
        // with O_DIRECTORY, a device or a pipe under this name is not touched
        let flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC;
        let directory = match open(&path, flags, Mode::empty()) {
            Ok(directory) => directory,
            Err(error) => {
                return Err(Error::Proc {
                    path,
                    source: error.into(),
                });
            }
        };
        match fstatfs(&directory) {
            Ok(stat) if stat.filesystem_type() == PROC_SUPER_MAGIC => Ok(Self(directory)),
            Ok(_) => Err(Error::NotProc { path }),
            Err(error) => Err(Error::Proc {
                path,
                source: error.into(),
            }),
        }
    }

    /// A directory of a test.
    #[cfg(test)]
    pub fn fixture(directory: &Path) -> Self {
        Self(File::open(directory).unwrap().into())
    }

    pub fn open_file(&self, path: &str) -> io::Result<File> {
        let flags = OFlag::O_RDONLY | OFlag::O_CLOEXEC;
        Ok(openat(&self.0, path, flags, Mode::empty())?.into())
    }

    pub fn read(&self, path: &str) -> io::Result<Vec<u8>> {
        let mut content = Vec::new();
        self.open_file(path)?.read_to_end(&mut content)?;
        Ok(content)
    }

    pub fn read_at_most(&self, path: &str, limit: u64) -> io::Result<Vec<u8>> {
        let mut content = Vec::new();
        self.open_file(path)?
            .take(limit)
            .read_to_end(&mut content)?;
        Ok(content)
    }

    /// All processes, by PID.
    pub fn pids(&self) -> io::Result<Vec<u32>> {
        let mut directory = Dir::from_fd(self.open_file(".")?.into())?;
        let mut pids: Vec<u32> = directory
            .iter()
            .filter_map(Result::ok)
            .filter_map(|entry| entry.file_name().to_str().ok()?.parse().ok())
            .collect();
        pids.sort_unstable();
        Ok(pids)
    }

    /// The number in a link such as `net:[4026531840]`, if the link is of this kind.
    pub fn link_inode(&self, path: &str, kind: &str) -> Option<u64> {
        inode_in_link(readlinkat(&self.0, path).ok()?.to_str()?, kind)
    }

    /// The inodes of the sockets that a process has open.
    pub fn sockets_of(&self, pid: u32) -> io::Result<Vec<u64>> {
        let path = format!("{pid}/fd");
        let mut directory = Dir::from_fd(self.open_file(&path)?.into())?;
        // a second handle, since the iterator borrows the first one
        let links = self.open_file(&path)?;
        Ok(directory
            .iter()
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let target = readlinkat(&links, entry.file_name()).ok()?;
                inode_in_link(target.to_str()?, "socket")
            })
            .collect())
    }
}

fn inode_in_link(target: &str, kind: &str) -> Option<u64> {
    target
        .strip_prefix(kind)?
        .strip_prefix(":[")?
        .strip_suffix(']')?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_have_a_kind_and_an_inode() {
        assert_eq!(inode_in_link("socket:[42]", "socket"), Some(42));
        assert_eq!(inode_in_link("pipe:[42]", "socket"), None);
        assert_eq!(inode_in_link("socket:[]", "socket"), None);
        assert_eq!(inode_in_link("/tmp/socket:[42]", "socket"), None);
    }

    #[test]
    fn a_prefix_must_hold_the_real_proc() {
        assert!(ProcFs::open(Path::new("")).is_ok());
        let fake = tempfile::tempdir().unwrap();
        assert!(matches!(ProcFs::open(fake.path()), Err(Error::Proc { .. })));
        std::fs::create_dir(fake.path().join("proc")).unwrap();
        assert!(matches!(
            ProcFs::open(fake.path()),
            Err(Error::NotProc { .. })
        ));
    }
}
