// SPDX-License-Identifier: GPL-3.0-or-later
//! Access to `/proc`, by default the one of this host.
//!
//! `local-listeners` runs as root for users who are not, and they choose the prefix. So the directory is opened once, it is
//! checked that the kernel made it, and everything is read relative to it.
//!
//! No link is followed on the way there. Through `/proc/<pid>/root` a user could lead us into a mount namespace of his own,
//! where he may put any file of the host in the place of one in a real `/proc`, and have us print it.

use std::fs::File;
use std::io::{self, Read};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Component, Path, PathBuf};

use nix::dir::Dir;
use nix::fcntl::{OFlag, open, openat};
use nix::sys::stat::Mode;
use nix::sys::statfs::{PROC_SUPER_MAGIC, fstatfs};
use rustix::fs::readlinkat_raw;
use rustix::path::Arg;

use crate::Error;

pub struct ProcFs(OwnedFd);

impl ProcFs {
    pub fn open(host_prefix: &Path) -> Result<Self, Error> {
        let mut path = PathBuf::from(host_prefix);
        // not `join`, which would drop the prefix
        path.as_mut_os_string().push("/proc");
        let checked = open_without_links(host_prefix).and_then(|directory| {
            let kind = fstatfs(&directory)?.filesystem_type();
            Ok((kind == PROC_SUPER_MAGIC).then_some(directory))
        });
        match checked {
            Ok(Some(directory)) => Ok(Self(directory)),
            Ok(None) => Err(Error::NotProc { path }),
            Err(source) => Err(Error::Proc { path, source }),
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
        link_inode(&self.0, path, kind)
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
            .filter_map(|entry| link_inode(&links, entry.file_name(), "socket"))
            .collect())
    }
}

/// Opens `<prefix>/proc`. With `O_DIRECTORY`, a device or a pipe under one of the names is not touched.
fn open_without_links(prefix: &Path) -> io::Result<OwnedFd> {
    let refused = |reason| Err(io::Error::new(io::ErrorKind::InvalidInput, reason));
    if !prefix.as_os_str().is_empty() && !prefix.is_absolute() {
        return refused("the path is not absolute");
    }
    let step = OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    let mut directory = open("/", step | OFlag::O_PATH, Mode::empty())?;
    for component in prefix.components() {
        match component {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(name) => {
                directory = openat(&directory, name, step | OFlag::O_PATH, Mode::empty())?;
            }
            Component::ParentDir | Component::Prefix(_) => return refused("the path has '..'"),
        }
    }
    Ok(openat(
        &directory,
        "proc",
        step | OFlag::O_RDONLY,
        Mode::empty(),
    )?)
}

/// There is one such link for each open file of the host, so the target is read into a buffer on the stack. A target that
/// is longer than any with an inode is cut, and then has no `]` at its end.
fn link_inode(directory: impl AsFd, path: impl Arg, kind: &str) -> Option<u64> {
    let mut buffer = [MaybeUninit::uninit(); 64];
    let (target, _) = readlinkat_raw(directory, path, &mut buffer).ok()?;
    inode_in_link(str::from_utf8(target).ok()?, kind)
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
    fn reads_the_inode_of_a_link() {
        let directory = tempfile::tempdir().unwrap();
        let long = format!("socket:[42]{}]", "/x".repeat(100));
        for (name, target) in [("socket", "socket:[18446744073709551615]"), ("long", &long)] {
            std::os::unix::fs::symlink(target, directory.path().join(name)).unwrap();
        }
        let proc = ProcFs::fixture(directory.path());
        assert_eq!(proc.link_inode("socket", "socket"), Some(u64::MAX));
        assert_eq!(proc.link_inode("socket", "net"), None);
        assert_eq!(proc.link_inode("long", "socket"), None);
        assert_eq!(proc.link_inode("missing", "socket"), None);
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

    #[test]
    fn a_prefix_is_a_plain_path() {
        assert!(ProcFs::open(Path::new("/")).is_ok());
        let directory = tempfile::tempdir().unwrap();
        let link = directory.path().join("host");
        std::os::unix::fs::symlink("/", &link).unwrap();
        // a link of a user, the way into the mounts of a process, and what could lead to either
        for prefix in [
            link.as_path(),
            Path::new("/proc/self/root"),
            Path::new("/tmp/.."),
            Path::new("."),
        ] {
            assert!(
                matches!(ProcFs::open(prefix), Err(Error::Proc { .. })),
                "{prefix:?}"
            );
        }
    }
}
