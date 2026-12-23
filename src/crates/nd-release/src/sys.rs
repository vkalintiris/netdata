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
use std::os::fd::{AsFd, OwnedFd};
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

    /// An operation that puts something new on the disk.
    fn create<T>(
        &self,
        name: &OsStr,
        call: impl FnOnce(&OwnedFd) -> rustix::io::Result<T>,
    ) -> Result<T> {
        self.on("create", name, |fd| {
            fault::space()?;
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
        self.create(name, |fd| {
            rfs::mkdirat(fd, name, Mode::from_raw_mode(0o700))
        })?;
        journal::created(self, name);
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
        let mut file = File::from(self.create(name, |fd| {
            rfs::openat(fd, name, flags, Mode::from_raw_mode(0o600))
        })?);
        journal::created(self, name);
        fault::space()
            .map_err(io::Error::from)
            .and_then(|()| write(&mut file))
            .map_err(|e| IoError::new("write", &self.join(name), e))?;
        own(&file, mode).map_err(|e| IoError::new("change the owner of", &self.join(name), e))?;
        journal::written(self, name);
        Ok(())
    }

    pub fn symlink(&self, target: &OsStr, name: impl AsRef<OsStr>) -> Result<()> {
        let name = name.as_ref();
        self.create(name, |fd| rfs::symlinkat(target, fd, name))?;
        journal::created(self, name);
        Ok(())
    }

    pub fn read_link(&self, name: impl AsRef<OsStr>) -> Result<OsString> {
        let name = name.as_ref();
        let target = self.on("read", name, |fd| rfs::readlinkat(fd, name, Vec::new()))?;
        Ok(OsString::from_vec(target.into_bytes()))
    }

    /// Gives a file or a link a second name.
    pub fn link(&self, name: &OsStr, to: &Dir) -> Result<()> {
        to.create(name, |to| {
            rfs::linkat(&self.fd, name, to, name, AtFlags::empty())
        })?;
        journal::linked(to, name);
        Ok(())
    }

    /// Replaces a file or a link of the new name at once: others see the old one or the new one.
    pub fn rename(&self, name: impl AsRef<OsStr>, to: &Dir, new: impl AsRef<OsStr>) -> Result<()> {
        let (name, new) = (name.as_ref(), new.as_ref());
        self.on("move", name, |from| {
            fault::point()?;
            rfs::renameat(from, name, &to.fd, new)
        })?;
        journal::moved(self, name, to, new);
        Ok(())
    }

    /// Lets two entries with the same name trade places, in one step.
    pub fn exchange(&self, name: impl AsRef<OsStr>, with: &Dir) -> Result<()> {
        let name = name.as_ref();
        self.on("exchange", name, |from| {
            fault::point()?;
            rfs::renameat_with(from, name, &with.fd, name, rfs::RenameFlags::EXCHANGE)
        })?;
        journal::exchanged(self, with, name);
        Ok(())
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
        let flags = match self.kind(name)? {
            None => return Ok(()),
            Some(Kind::Dir) => {
                self.dir(name)?.clear()?;
                AtFlags::REMOVEDIR
            }
            Some(_) => AtFlags::empty(),
        };
        self.on("remove", name, |fd| {
            fault::point()?;
            rfs::unlinkat(fd, name, flags)
        })?;
        journal::removed(self, name);
        Ok(())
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
            fault::meanwhile();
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

    /// The beginning of a file that may be damaged, as far as it can be read.
    pub fn read_what_is_left(&self, name: &str, most: u64) -> Vec<u8> {
        let mut data = Vec::new();
        if let Ok(file) = self.open_file(name) {
            let _ = file.take(most).read_to_end(&mut data);
        }
        data
    }

    /// Makes the names in this directory survive a power loss.
    pub fn sync(&self) -> Result<()> {
        fault::point()
            .and_then(|()| rfs::fsync(&self.fd))
            .map_err(|e| IoError::new("flush", &self.path, e))?;
        journal::flushed(&self.fd);
        Ok(())
    }

    /// Makes the contents of a file survive a power loss, but not its name.
    pub fn sync_file(&self, name: impl AsRef<OsStr>) -> Result<()> {
        let name = name.as_ref();
        let file = self.open_file(name)?;
        fault::point()
            .and_then(|()| rfs::fsync(&file))
            .map_err(|e| IoError::new("flush", &self.join(name), e))?;
        journal::flushed(&file);
        Ok(())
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
                Some(Kind::File) => self.sync_file(&name)?,
                _ => {}
            }
        }
        self.sync()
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

    /// Whether only this user can change what the directory holds, or root, whose store everybody may read.
    pub fn is_private(&self) -> Result<bool> {
        let stat = rfs::fstat(&self.fd).map_err(|e| IoError::new("look up", &self.path, e))?;
        let owners = [rustix::process::geteuid(), Uid::ROOT];
        let is_owned = owners.iter().any(|uid| uid.as_raw() == stat.st_uid);
        Ok(is_owned && stat.st_mode & 0o022 == 0)
    }

    /// Whether it is as the store made it.
    pub fn is_owned(&self, mode: u32) -> Result<bool> {
        is_owned(&self.fd, mode).map_err(|e| IoError::new("look up", &self.path, e))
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
fn own(fd: &impl AsFd, mode: u32) -> rustix::io::Result<()> {
    // Some file systems need space even for this, and a store on a full disk must open.
    if is_owned(fd, mode)? {
        return Ok(());
    }
    fault::space()?;
    let (uid, gid) = owner();
    rfs::fchown(fd, Some(uid), Some(gid))?;
    rfs::fchmod(fd, Mode::from_raw_mode(mode))
}

pub fn is_owned(fd: &impl AsFd, mode: u32) -> rustix::io::Result<bool> {
    let stat = rfs::fstat(fd)?;
    Ok(
        (stat.st_uid, stat.st_gid) == (owner().0.as_raw(), owner().1.as_raw())
            && stat.st_mode & 0o7777 == mode,
    )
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
#[cfg(test)]
pub mod fault;
#[cfg(not(test))]
mod fault {
    pub fn point() -> rustix::io::Result<()> {
        Ok(())
    }

    /// Before a change that takes space.
    pub fn space() -> rustix::io::Result<()> {
        Ok(())
    }

    /// Where another process may change what was just looked at.
    pub fn meanwhile() {}
}

pub use fault::meanwhile;

/// Lets the tests find out what a loss of power could leave on the disk.
#[cfg(test)]
pub mod journal;
#[cfg(not(test))]
mod journal {
    use super::{AsFd, Dir, OsStr};

    pub fn created(_: &Dir, _: &OsStr) {}
    pub fn linked(_: &Dir, _: &OsStr) {}
    pub fn written(_: &Dir, _: &OsStr) {}
    pub fn moved(_: &Dir, _: &OsStr, _: &Dir, _: &OsStr) {}
    pub fn exchanged(_: &Dir, _: &Dir, _: &OsStr) {}
    pub fn removed(_: &Dir, _: &OsStr) {}
    pub fn flushed(_: impl AsFd) {}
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

    /// Whoever can write to the directory swaps the file between the look at it and the opening of it.
    #[test]
    fn a_file_is_looked_at_again_when_it_is_open() {
        let temp = tempfile::tempdir().unwrap();
        let dir = Dir::open(temp.path()).unwrap();
        for swap in [false, true] {
            std::fs::write(temp.path().join("file"), "x").unwrap();
            let path = temp.path().to_owned();
            if swap {
                fault::when_possible(move || {
                    std::fs::remove_file(path.join("file")).unwrap();
                    let mode = Mode::from_raw_mode(0o644);
                    rfs::mknodat(CWD, path.join("file"), rfs::FileType::Fifo, mode, 0).unwrap();
                });
            }
            match dir.open_file("file") {
                Ok(_) => assert!(!swap),
                Err(e) => assert!(swap && e.is(Errno::INVAL), "{e}"),
            }
        }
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
