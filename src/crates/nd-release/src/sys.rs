// SPDX-License-Identifier: GPL-3.0-or-later

//! Files and directories, reached so that no link can lead elsewhere.
//!
//! Every operation names one entry of an open directory and never follows a link in it. Longer paths are walked one
//! directory at a time. openat2() would do the same in one call, but Linux 4.18 does not have it, and a second way that
//! only old systems use would hardly be tested.

use rustix::fs::{self as rfs, AtFlags, CWD, FlockOperation, Gid, Mode, OFlags, Uid};
use rustix::io::Errno;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

pub const DIR_MODE: u32 = 0o755;

/// A system call that failed, with what an administrator needs to look into it.
#[derive(Debug, thiserror::Error)]
#[error("cannot {action} {}: {source}", .path.display())]
pub struct IoError {
    pub action: &'static str,
    pub path: PathBuf,
    pub source: io::Error,
}

pub type Result<T> = std::result::Result<T, IoError>;

impl IoError {
    pub fn new(action: &'static str, path: &Path, source: impl Into<io::Error>) -> Self {
        IoError {
            action,
            path: path.to_owned(),
            source: source.into(),
        }
    }

    pub fn is(&self, errno: Errno) -> bool {
        self.source.raw_os_error() == Some(errno.raw_os_error())
    }
}

/// An open directory. The path is only for messages.
#[derive(Debug)]
pub struct Dir {
    fd: OwnedFd,
    path: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Dir,
    File,
    Link,
    Other,
}

impl Kind {
    fn of(mode: rfs::RawMode) -> Self {
        match rfs::FileType::from_raw_mode(mode) {
            rfs::FileType::Directory => Kind::Dir,
            rfs::FileType::RegularFile => Kind::File,
            rfs::FileType::Symlink => Kind::Link,
            _ => Kind::Other,
        }
    }
}

const OPEN_DIR: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::CLOEXEC);

impl Dir {
    /// Opens a directory the administrator named, so links on the way are fine.
    pub fn open(path: &Path) -> Result<Self> {
        let fd = rfs::openat(CWD, path, OPEN_DIR, Mode::empty())
            .map_err(|e| IoError::new("open", path, e))?;
        Ok(Dir {
            fd,
            path: path.to_owned(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn join(&self, name: impl AsRef<OsStr>) -> PathBuf {
        self.path.join(name.as_ref())
    }

    /// An operation on one entry. A name with a slash would leave this directory.
    fn on<T>(
        &self,
        action: &'static str,
        name: &OsStr,
        call: impl FnOnce(&OwnedFd) -> rustix::io::Result<T>,
    ) -> Result<T> {
        let plain =
            !matches!(name.as_bytes(), b"" | b"." | b"..") && !name.as_bytes().contains(&b'/');
        let result = if plain {
            call(&self.fd)
        } else {
            Err(Errno::INVAL)
        };
        result.map_err(|e| IoError::new(action, &self.join(name), e))
    }

    /// An operation that changes the disk.
    fn change<T>(
        &self,
        action: &'static str,
        name: &OsStr,
        call: impl FnOnce(&OwnedFd) -> rustix::io::Result<T>,
    ) -> Result<T> {
        self.on(action, name, |fd| {
            fault::point()?;
            call(fd)
        })
    }

    pub fn dir(&self, name: impl AsRef<OsStr>) -> Result<Dir> {
        let name = name.as_ref();
        let fd = self.on("open", name, |fd| {
            rfs::openat(fd, name, OPEN_DIR | OFlags::NOFOLLOW, Mode::empty())
        })?;
        Ok(Dir {
            fd,
            path: self.join(name),
        })
    }

    /// None if nothing has that name.
    pub fn kind(&self, name: impl AsRef<OsStr>) -> Result<Option<Kind>> {
        let name = name.as_ref();
        self.on("look up", name, |fd| {
            match rfs::statat(fd, name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) => Ok(Some(Kind::of(stat.st_mode as rfs::RawMode))),
                Err(Errno::NOENT) => Ok(None),
                Err(e) => Err(e),
            }
        })
    }

    pub fn make_dir(&self, name: impl AsRef<OsStr>, mode: u32) -> Result<Dir> {
        let name = name.as_ref();
        // Nobody else gets in before the owner and the mode are right.
        self.change("create", name, |fd| {
            rfs::mkdirat(fd, name, Mode::from_raw_mode(0o700))
        })?;
        let dir = self.dir(name)?;
        dir.set_owner(mode)?;
        Ok(dir)
    }

    /// Also corrects the owner and the mode, which a crash may have left as they were on creation.
    pub fn open_or_make_dir(&self, name: &str, mode: u32) -> Result<Dir> {
        if self.kind(name)?.is_none() {
            return self.make_dir(name, mode);
        }
        let dir = self.dir(name)?;
        dir.set_owner(mode)?;
        Ok(dir)
    }

    /// Makes the directory belong to root, with this mode, whatever it inherited.
    pub fn set_owner(&self, mode: u32) -> Result<()> {
        own(&self.fd, mode).map_err(|e| IoError::new("change the owner of", &self.path, e))
    }

    /// Creates a file with this content, as of now not on disk. Fails if the name is taken.
    pub fn write_file(
        &self,
        name: impl AsRef<OsStr>,
        mode: u32,
        write: impl FnOnce(&mut File) -> io::Result<()>,
    ) -> Result<()> {
        let name = name.as_ref();
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mut file = File::from(self.change("create", name, |fd| {
            rfs::openat(fd, name, flags, Mode::from_raw_mode(0o600))
        })?);
        fault::point()
            .map_err(io::Error::from)
            .and_then(|()| write(&mut file))
            .map_err(|e| IoError::new("write", &self.join(name), e))?;
        own(&file, mode).map_err(|e| IoError::new("change the owner of", &self.join(name), e))
    }

    pub fn symlink(&self, target: &OsStr, name: impl AsRef<OsStr>) -> Result<()> {
        let name = name.as_ref();
        self.change("create", name, |fd| rfs::symlinkat(target, fd, name))
    }

    pub fn read_link(&self, name: impl AsRef<OsStr>) -> Result<OsString> {
        let name = name.as_ref();
        let target = self.on("read", name, |fd| rfs::readlinkat(fd, name, Vec::new()))?;
        Ok(OsString::from_vec(target.into_bytes()))
    }

    /// Gives a file or a link a second name.
    pub fn link(&self, name: &OsStr, to: &Dir) -> Result<()> {
        to.change("create", name, |to| {
            rfs::linkat(&self.fd, name, to, name, AtFlags::empty())
        })
    }

    /// Replaces a file or a link of the new name at once: others see the old one or the new one.
    pub fn rename(&self, name: impl AsRef<OsStr>, to: &Dir, new: impl AsRef<OsStr>) -> Result<()> {
        let (name, new) = (name.as_ref(), new.as_ref());
        to.change("create", new, |to| rfs::renameat(&self.fd, name, to, new))
    }

    pub fn entries(&self) -> Result<Vec<OsString>> {
        let error = |e: Errno| IoError::new("list", &self.path, e);
        let mut names = Vec::new();
        for entry in rfs::Dir::read_from(&self.fd).map_err(error)? {
            let name = entry.map_err(error)?.file_name().to_bytes().to_vec();
            if !matches!(&name[..], b"." | b"..") {
                names.push(OsString::from_vec(name));
            }
        }
        Ok(names)
    }

    /// Removes whatever has that name. Succeeds if there is nothing.
    pub fn remove(&self, name: impl AsRef<OsStr>) -> Result<()> {
        let name = name.as_ref();
        match self.kind(name)? {
            None => Ok(()),
            Some(Kind::Dir) => {
                self.dir(name)?.clear()?;
                self.change("remove", name, |fd| {
                    rfs::unlinkat(fd, name, AtFlags::REMOVEDIR)
                })
            }
            Some(_) => self.change("remove", name, |fd| {
                rfs::unlinkat(fd, name, AtFlags::empty())
            }),
        }
    }

    pub fn clear(&self) -> Result<()> {
        self.entries()?
            .iter()
            .try_for_each(|name| self.remove(name))
    }

    /// Opens a regular file for reading, whatever else someone may have put there: opening a FIFO would wait, and
    /// opening a device can have effects.
    pub fn open_file(&self, name: impl AsRef<OsStr>) -> Result<File> {
        let name = name.as_ref();
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let file = File::from(self.on("open", name, |fd| {
            if Kind::of(rfs::statat(fd, name, AtFlags::SYMLINK_NOFOLLOW)?.st_mode as _)
                != Kind::File
            {
                return Err(Errno::INVAL);
            }
            rfs::openat(fd, name, flags, Mode::empty())
        })?);
        // It may have been replaced since.
        match file.metadata() {
            Ok(meta) if meta.is_file() => Ok(file),
            Ok(_) => Err(IoError::new("open", &self.join(name), Errno::INVAL)),
            Err(e) => Err(IoError::new("open", &self.join(name), e)),
        }
    }

    /// Reads a small file. None if it does not exist.
    pub fn read_file(&self, name: &str, most: u64) -> Result<Option<Vec<u8>>> {
        let file = match self.open_file(name) {
            Err(e) if e.is(Errno::NOENT) => return Ok(None),
            other => other?,
        };
        let mut data = Vec::new();
        file.take(most + 1)
            .read_to_end(&mut data)
            .map_err(|e| IoError::new("read", &self.join(name), e))?;
        if data.len() as u64 > most {
            return Err(IoError::new("read", &self.join(name), Errno::FBIG));
        }
        Ok(Some(data))
    }

    /// Makes the names in this directory survive a power loss.
    pub fn sync(&self) -> Result<()> {
        fault::point()
            .and_then(|()| rfs::fsync(&self.fd))
            .map_err(|e| IoError::new("flush", &self.path, e))
    }

    /// Makes everything below this directory survive a power loss.
    pub fn sync_tree(&self) -> Result<()> {
        // One flush of the file system is much faster than one for each of thousands of files, but before Linux 5.8 it
        // does not report errors. The walk does, and has nothing left to write.
        fault::point()
            .and_then(|()| rfs::syncfs(&self.fd))
            .map_err(|e| IoError::new("flush", &self.path, e))?;
        self.sync_each()
    }

    fn sync_each(&self) -> Result<()> {
        for name in self.entries()? {
            match self.kind(&name)? {
                Some(Kind::Dir) => self.dir(&name)?.sync_each()?,
                Some(Kind::File) => self
                    .open_file(&name)?
                    .sync_all()
                    .map_err(|e| IoError::new("flush", &self.join(&name), e))?,
                _ => {}
            }
        }
        rfs::fsync(&self.fd).map_err(|e| IoError::new("flush", &self.path, e))
    }

    /// Fails with WOULDBLOCK while someone else holds the lock, which lasts as long as the result.
    pub fn lock(&self, name: &str) -> Result<File> {
        let flags = OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let name = OsStr::new(name);
        self.on("lock", name, |fd| {
            // Whoever can open the file can lock it, so nobody else may.
            let file = rfs::openat(fd, name, flags, Mode::from_raw_mode(0o600))?;
            rfs::flock(&file, FlockOperation::NonBlockingLockExclusive)?;
            Ok(File::from(file))
        })
    }

    /// Whether only this user can change what the directory holds.
    pub fn is_private(&self) -> Result<bool> {
        let stat = rfs::fstat(&self.fd).map_err(|e| IoError::new("look up", &self.path, e))?;
        Ok(stat.st_uid == rustix::process::geteuid().as_raw() && stat.st_mode & 0o022 == 0)
    }

    pub fn free_space(&self) -> Result<Space> {
        let stat = rfs::fstatvfs(&self.fd).map_err(|e| IoError::new("look up", &self.path, e))?;
        Ok(Space {
            bytes: stat.f_bavail.saturating_mul(stat.f_frsize),
            // Some file systems have no fixed number of files, and say that they have none.
            files: if stat.f_files == 0 {
                u64::MAX
            } else {
                stat.f_favail
            },
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Space {
    pub bytes: u64,
    pub files: u64,
}

/// Sets the owner and the mode that the store gives everything. A parent directory with the setgid bit would otherwise
/// pass on its group. The mode comes last, because it also limits what an inherited access list grants.
fn own(fd: &impl std::os::fd::AsFd, mode: u32) -> rustix::io::Result<()> {
    fault::point()?;
    let (uid, gid) = owner();
    rfs::fchown(fd, Some(uid), Some(gid))?;
    rfs::fchmod(fd, Mode::from_raw_mode(mode))
}

/// Root, except in tests, which run as anyone.
fn owner() -> (Uid, Gid) {
    let uid = rustix::process::geteuid();
    if uid.is_root() {
        (uid, Gid::ROOT)
    } else {
        (uid, rustix::process::getegid())
    }
}

/// Writes all of a small file.
pub fn all(data: &[u8]) -> impl FnOnce(&mut File) -> io::Result<()> + '_ {
    move |file| file.write_all(data)
}

/// Lets the tests stop or fail the store before each change it makes to the disk.
#[cfg(not(test))]
mod fault {
    pub fn point() -> rustix::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
pub mod fault {
    use rustix::io::Errno;
    use std::cell::Cell;
    use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

    #[derive(Clone, Copy)]
    pub enum Mode {
        /// Ends the work on the spot, as if the process were killed: nothing in the crate runs on unwinding.
        Crash,
        Error(Errno),
    }

    thread_local! {
        static PLAN: Cell<Option<(usize, Mode)>> = const { Cell::new(None) };
    }

    struct Crashed;

    pub fn point() -> rustix::io::Result<()> {
        match PLAN.get() {
            None => Ok(()),
            Some((0, mode)) => {
                PLAN.set(None);
                match mode {
                    Mode::Crash => resume_unwind(Box::new(Crashed)),
                    Mode::Error(errno) => Err(errno),
                }
            }
            Some((n, mode)) => {
                PLAN.set(Some((n - 1, mode)));
                Ok(())
            }
        }
    }

    pub enum Outcome<T> {
        /// The work ended before the fault was due.
        Finished(T),
        Crashed,
        Failed(T),
    }

    /// Does some work with a fault before its change number `n`.
    pub fn inject<T>(n: usize, mode: Mode, work: impl FnOnce() -> T) -> Outcome<T> {
        PLAN.set(Some((n, mode)));
        let result = catch_unwind(AssertUnwindSafe(work));
        let unused = PLAN.take().is_some();
        match result {
            Ok(value) if unused => Outcome::Finished(value),
            Ok(value) => Outcome::Failed(value),
            Err(payload) if payload.is::<Crashed>() => Outcome::Crashed,
            Err(payload) => resume_unwind(payload),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    #[test]
    fn links_are_not_followed() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        std::fs::create_dir_all(base.join("dir/sub")).unwrap();
        std::fs::write(base.join("dir/file"), "x").unwrap();
        symlink("dir", base.join("link")).unwrap();
        symlink("dir/file", base.join("file-link")).unwrap();
        let dir = Dir::open(base).unwrap();
        assert!(dir.dir("dir").is_ok());
        assert!(dir.dir("link").unwrap_err().is(Errno::NOTDIR));
        assert!(dir.open_file("file-link").unwrap_err().is(Errno::INVAL));
        for name in ["", ".", "..", "dir/file", "/etc/passwd"] {
            assert!(dir.kind(name).unwrap_err().is(Errno::INVAL), "{name}");
            assert!(dir.remove(name).unwrap_err().is(Errno::INVAL), "{name}");
        }
        dir.remove("link").unwrap();
        assert!(base.join("dir/file").exists());
        dir.remove("dir").unwrap();
        dir.remove("dir").unwrap();
        assert!(!base.join("dir").exists());
    }

    #[test]
    fn a_fifo_is_not_opened() {
        let temp = tempfile::tempdir().unwrap();
        let dir = Dir::open(temp.path()).unwrap();
        rfs::mknodat(
            &dir.fd,
            "fifo",
            rfs::FileType::Fifo,
            Mode::from_raw_mode(0o644),
            0,
        )
        .unwrap();
        assert!(dir.open_file("fifo").unwrap_err().is(Errno::INVAL));
        assert!(dir.read_file("fifo", 10).unwrap_err().is(Errno::INVAL));
        assert_eq!(dir.read_file("none", 10).unwrap(), None);
    }

    #[test]
    fn modes_do_not_depend_on_the_surroundings() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(temp.path(), PermissionsExt::from_mode(0o2777)).unwrap();
        let dir = Dir::open(temp.path()).unwrap();
        assert!(!dir.is_private().unwrap());
        let new = dir.make_dir("new", 0o755).unwrap();
        assert!(new.is_private().unwrap());
        new.write_file("file", 0o644, all(b"x")).unwrap();
        let mode = |path: &str| temp.path().join(path).metadata().unwrap().mode() & 0o7777;
        assert_eq!((mode("new"), mode("new/file")), (0o755, 0o644));
    }
}
