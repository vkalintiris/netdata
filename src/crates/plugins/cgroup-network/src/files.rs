// SPDX-License-Identifier: GPL-3.0-or-later
//! Opens what a caller names. A path is first opened as a mere handle, which has no effect on a FIFO or a device; type
//! and file system are checked on that handle, and the same file is then opened through `/proc/self/fd`.

use std::{
    fs::File,
    io::{self, Read, Take},
    os::fd::{AsRawFd, OwnedFd},
    path::Path,
};

use nix::{
    fcntl::{OFlag, open, openat},
    sys::{
        stat::{Mode, SFlag, fstat},
        statfs::{FsType, NSFS_MAGIC, PROC_SUPER_MAGIC, fstatfs},
    },
};

/// Which file systems a file may be on.
pub type Accept = fn(FsType) -> bool;

const HANDLE: OFlag = OFlag::O_PATH.union(OFlag::O_CLOEXEC);

fn refused() -> io::Error {
    io::Error::other("not the expected kind of file")
}

fn require(handle: &OwnedFd, accept: Accept) -> io::Result<()> {
    if !accept(fstatfs(handle)?.filesystem_type()) {
        return Err(refused());
    }
    Ok(())
}

const DIRECTORY: OFlag = HANDLE.union(OFlag::O_DIRECTORY).union(OFlag::O_NOFOLLOW);

/// A handle of a directory that is not a symbolic link.
pub fn directory(path: &Path, accept: Accept) -> io::Result<OwnedFd> {
    let handle = open(path, DIRECTORY, Mode::empty())?;
    require(&handle, accept)?;
    Ok(handle)
}

/// The same for an entry of a directory that is open already.
pub fn directory_below(base: &OwnedFd, name: &str, accept: Accept) -> io::Result<OwnedFd> {
    let handle = openat(base, name, DIRECTORY, Mode::empty())?;
    require(&handle, accept)?;
    Ok(handle)
}

/// Opens a regular file, of which at most `limit` bytes can be read. A symbolic link is an `ELOOP` error.
pub fn regular(path: &Path, accept: Accept, limit: u64) -> io::Result<Take<File>> {
    let handle = open(path, HANDLE | OFlag::O_NOFOLLOW, Mode::empty())?;
    let kind = SFlag::from_bits_truncate(fstat(&handle)?.st_mode) & SFlag::S_IFMT;
    if kind == SFlag::S_IFLNK {
        return Err(io::Error::from_raw_os_error(libc::ELOOP));
    }
    if kind != SFlag::S_IFREG {
        return Err(refused());
    }
    require(&handle, accept)?;
    Ok(reopen(&handle)?.take(limit))
}

/// The network namespace of a process. `proc` is a handle of a procfs, `process` is a pid or `self`. Whoever enters it
/// must pass `CLONE_NEWNET` to `setns`: the kernel then refuses every file that is not a network namespace.
pub fn network_namespace(proc: &OwnedFd, process: &str) -> io::Result<File> {
    let name = format!("{process}/ns/net");
    let link = openat(
        proc,
        name.as_str(),
        HANDLE | OFlag::O_NOFOLLOW,
        Mode::empty(),
    )?;
    let kind = SFlag::from_bits_truncate(fstat(&link)?.st_mode) & SFlag::S_IFMT;
    let kernel_link =
        kind == SFlag::S_IFLNK && fstatfs(&link)?.filesystem_type() == PROC_SUPER_MAGIC;
    // this link is followed: the kernel makes it, and what it leads to is checked
    let handle = openat(proc, name.as_str(), HANDLE, Mode::empty())?;
    if !is_namespace_file(kernel_link, fstatfs(&handle)?.filesystem_type()) {
        return Err(refused());
    }
    reopen(&handle)
}

/// Namespaces are files of nsfs since Linux 3.19. From 3.8 to 3.18, which includes the 3.10 of CentOS 7, they are files
/// of procfs; one of those counts only when the kernel's own link led to it, not a file or link that someone put there.
fn is_namespace_file(kernel_link: bool, target: FsType) -> bool {
    target == NSFS_MAGIC || (kernel_link && target == PROC_SUPER_MAGIC)
}

fn reopen(handle: &OwnedFd) -> io::Result<File> {
    File::open(format!("/proc/self/fd/{}", handle.as_raw_fd()))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use nix::sys::statfs::TMPFS_MAGIC;

    use crate::test_support::tree;

    use super::*;

    fn any(_: FsType) -> bool {
        true
    }

    fn content(path: &Path, accept: Accept) -> io::Result<String> {
        let mut text = String::new();
        regular(path, accept, 4)?.read_to_string(&mut text)?;
        Ok(text)
    }

    #[test]
    fn a_regular_file_of_an_accepted_file_system_is_read_up_to_the_limit() {
        let dir = tree(&[("file", "123456")]);
        let file = dir.path().join("file");
        assert_eq!(content(&file, any).unwrap(), "1234");
        assert!(content(&file, |kind| kind == PROC_SUPER_MAGIC).is_err());
    }

    #[test]
    fn links_fifos_devices_and_directories_are_not_opened() {
        let dir = tree(&[("file", "1")]);
        let link = dir.path().join("link");
        symlink(dir.path().join("file"), &link).unwrap();
        let error = content(&link, any).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::ELOOP));
        let fifo = dir.path().join("fifo");
        nix::unistd::mkfifo(&fifo, Mode::S_IRWXU).unwrap();
        for path in [fifo.as_path(), Path::new("/dev/zero"), dir.path()] {
            assert!(content(path, any).is_err(), "{path:?}");
        }
    }

    #[test]
    fn only_a_namespace_passes_for_one() {
        let proc = directory(Path::new("/proc"), |kind| kind == PROC_SUPER_MAGIC).unwrap();
        assert!(network_namespace(&proc, "self").is_ok());
        let fake = tree(&[("1/ns/net", ""), ("2/ns/x", "")]);
        symlink("/proc/version", fake.path().join("2/ns/net")).unwrap();
        let fake = directory(fake.path(), any).unwrap();
        for process in ["1", "2"] {
            assert!(network_namespace(&fake, process).is_err(), "{process}");
        }
    }

    #[test]
    fn what_old_and_new_kernels_have_for_a_namespace() {
        assert!(is_namespace_file(true, NSFS_MAGIC));
        assert!(is_namespace_file(true, PROC_SUPER_MAGIC));
        assert!(!is_namespace_file(false, PROC_SUPER_MAGIC));
        assert!(!is_namespace_file(true, TMPFS_MAGIC));
    }
}
