// SPDX-License-Identifier: GPL-3.0-or-later

//! Directories in which users other than root may change something at any moment.
//!
//! Everything is relative to an open directory, and no link is followed. So a name can stand for another file than a
//! moment ago, but never for one outside of the directory.

use crate::links;
use crate::state::{c_string, open_directory, open_trusted};
use crate::sys::check;
use std::ffi::{CStr, CString, OsStr};
use std::fs::{self, File};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

pub struct Dir(pub File);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Directory,
    File,
    Link,
    /// A pipe, a socket or a device.
    Special,
}

/// What a name stands for.
pub struct Entry {
    pub kind: Kind,
    pub uid: libc::uid_t,
    pub gid: libc::gid_t,
}

impl Dir {
    /// Opens a directory that may belong to another user. Links that lead to it are followed, because an administrator may
    /// have moved it to a larger disk, but only if nobody but root can change them.
    pub fn open(path: &Path) -> Result<Self, String> {
        let real = links::resolve(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let (parent, name) = Self::parent(&real)?;
        // This follows nothing, so a link that somebody puts there now is an error.
        open_directory(Some(&parent.0), &name, libc::O_RDONLY)
            .map(Dir)
            .map_err(|e| format!("{}: {e}", path.display()))
    }

    /// The directory that a path is in, and its name there.
    pub fn parent(path: &Path) -> Result<(Self, CString), String> {
        let error = |e: String| format!("{}: {e}", path.display());
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return Err(error("it is not a path of a directory".into()));
        };
        let opened = match (parent.parent(), parent.file_name()) {
            (Some(above), Some(name)) => {
                let above = open_trusted(above).map_err(error)?;
                open_directory(
                    Some(&above),
                    &c_string(name).map_err(error)?,
                    libc::O_RDONLY,
                )
            }
            _ => open_directory(None, c"/", libc::O_RDONLY),
        };
        let opened = opened.map_err(error)?;
        let meta = opened.metadata().map_err(|e| error(e.to_string()))?;
        // On Ubuntu, a group of the system can write to /var/log.
        if meta.uid() != 0 || meta.mode() & 0o002 != 0 {
            return Err(error(
                "others than root can change the directory above it".into(),
            ));
        }
        Ok((Dir(opened), c_string(name).map_err(error)?))
    }

    fn fd(&self) -> libc::c_int {
        self.0.as_raw_fd()
    }

    pub fn sub(&self, name: &CStr) -> io::Result<Dir> {
        let flags = libc::O_RDONLY | libc::O_DIRECTORY;
        self.open_at(name, flags, 0).map(Dir)
    }

    pub fn names(&self) -> io::Result<Vec<CString>> {
        // The link leads to the open directory, whatever its name is now.
        let entries = fs::read_dir(format!("/proc/self/fd/{}", self.fd()))?;
        let mut names = Vec::new();
        for entry in entries {
            // The kernel ends them with a NUL byte.
            names.push(CString::new(entry?.file_name().into_vec()).map_err(io::Error::other)?);
        }
        names.sort();
        Ok(names)
    }

    /// None if there is nothing with this name.
    pub fn entry(&self, name: &CStr) -> io::Result<Option<Entry>> {
        // SAFETY: the name is a valid string, and stat is plain data the call fills in.
        let found = unsafe {
            let mut found: libc::stat = std::mem::zeroed();
            let flags = libc::AT_SYMLINK_NOFOLLOW;
            check(libc::fstatat(self.fd(), name.as_ptr(), &mut found, flags)).map(|_| found)
        };
        match found {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
            Ok(found) => Ok(Some(Entry {
                kind: match found.st_mode & libc::S_IFMT {
                    libc::S_IFDIR => Kind::Directory,
                    libc::S_IFREG => Kind::File,
                    libc::S_IFLNK => Kind::Link,
                    _ => Kind::Special,
                },
                uid: found.st_uid,
                gid: found.st_gid,
            })),
        }
    }

    /// Only a regular file can be read. Whatever else has taken its place is not waited for.
    pub fn read(&self, name: &CStr) -> io::Result<File> {
        let file = self.open_at(name, libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOCTTY, 0)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("it is not a file"));
        }
        Ok(file)
    }

    /// Creates a file that nobody else can open yet, in place of one with this name.
    pub fn create(&self, name: &CStr) -> io::Result<File> {
        self.remove(name)?;
        self.open_at(name, libc::O_RDWR | libc::O_CREAT | libc::O_EXCL, 0o600)
    }

    fn open_at(&self, name: &CStr, flags: libc::c_int, mode: libc::c_uint) -> io::Result<File> {
        let flags = flags | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: the name is a valid string, and the new descriptor is owned by nobody else.
        check(unsafe { libc::openat(self.fd(), name.as_ptr(), flags, mode) })
            .map(|fd| unsafe { File::from_raw_fd(fd) })
    }

    pub fn make_dir(&self, name: &CStr) -> io::Result<()> {
        // SAFETY: the name is a valid string.
        check(unsafe { libc::mkdirat(self.fd(), name.as_ptr(), 0o700) }).map(drop)
    }

    pub fn read_link(&self, name: &CStr) -> io::Result<CString> {
        let mut target = vec![0_u8; libc::PATH_MAX as usize];
        // SAFETY: the name is a valid string, and the call writes at most the given size.
        let size = unsafe {
            let buffer = target.as_mut_ptr().cast();
            libc::readlinkat(self.fd(), name.as_ptr(), buffer, target.len())
        };
        target.truncate(usize::try_from(size).map_err(|_| io::Error::last_os_error())?);
        CString::new(target).map_err(io::Error::other)
    }

    /// The owner of a link means nothing, except to who may remove it.
    pub fn make_link(&self, name: &CStr, target: &CStr, owner: &Entry) -> io::Result<()> {
        // SAFETY: both are valid strings.
        unsafe {
            check(libc::symlinkat(target.as_ptr(), self.fd(), name.as_ptr()))?;
            let flags = libc::AT_SYMLINK_NOFOLLOW;
            check(libc::fchownat(
                self.fd(),
                name.as_ptr(),
                owner.uid,
                owner.gid,
                flags,
            ))
            .map(drop)
        }
    }

    /// A name that nothing has: the same with something at its end.
    pub fn free_name(&self, name: &CStr, end: &str) -> io::Result<CString> {
        for number in 0..1000 {
            let mut new = [name.to_bytes(), end.as_bytes()].concat();
            if number > 0 {
                new.extend(format!(".{number}").bytes());
            }
            let new = CString::new(new).map_err(io::Error::other)?;
            if self.entry(&new)?.is_none() {
                return Ok(new);
            }
        }
        Err(io::Error::other(format!(
            "there are too many files with '{end}' at the end"
        )))
    }

    pub fn rename(&self, from: &CStr, to: &CStr) -> io::Result<()> {
        // SAFETY: both are valid strings.
        check(unsafe { libc::renameat(self.fd(), from.as_ptr(), self.fd(), to.as_ptr()) }).map(drop)
    }

    /// Removes anything but a directory. Nothing to remove is fine.
    pub fn remove(&self, name: &CStr) -> io::Result<()> {
        // SAFETY: the name is a valid string.
        match check(unsafe { libc::unlinkat(self.fd(), name.as_ptr(), 0) }) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Removes all that is in it.
    pub fn clear(&self) -> io::Result<()> {
        for name in self.names()? {
            self.remove_all(&name)?;
        }
        Ok(())
    }

    /// Removes anything, a directory with all that is in it.
    pub fn remove_all(&self, name: &CStr) -> io::Result<()> {
        let entry = self.entry(name)?;
        if entry.is_none_or(|entry| entry.kind != Kind::Directory) {
            return self.remove(name);
        }
        self.sub(name)?.clear()?;
        // SAFETY: the name is a valid string.
        check(unsafe { libc::unlinkat(self.fd(), name.as_ptr(), libc::AT_REMOVEDIR) }).map(drop)
    }

    /// Writes the whole file system to the disk.
    pub fn sync(&self) -> io::Result<()> {
        // SAFETY: the descriptor is open.
        check(unsafe { libc::syncfs(self.fd()) }).map(drop)
    }
}

/// For messages. A name can have line breaks and control characters, which must not get into a log.
pub fn printable(name: &[u8]) -> String {
    let text = OsStr::from_bytes(name).to_string_lossy();
    text.chars()
        .flat_map(|c| {
            if c.is_control() {
                c.escape_default().collect()
            } else {
                vec![c]
            }
        })
        .collect()
}

pub fn shown(path: &Path) -> String {
    printable(path.as_os_str().as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// What happens if a link takes the place of something between two calls.
    #[test]
    fn a_link_is_never_followed() {
        let path = std::env::temp_dir().join(format!("nd-dir-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("dir")).unwrap();
        fs::write(path.join("file"), "x").unwrap();
        symlink("dir", path.join("to-dir")).unwrap();
        symlink("file", path.join("to-file")).unwrap();
        let dir = Dir(File::open(&path).unwrap());
        assert!(dir.sub(c"dir").is_ok() && dir.read(c"file").is_ok());
        assert!(dir.sub(c"to-dir").is_err());
        assert!(dir.read(c"to-file").is_err());
        assert!(dir.read(c"dir").is_err());
        assert_eq!(printable(b"a\nb\x1b"), "a\\nb\\u{1b}");
        fs::remove_dir_all(&path).unwrap();
    }
}
