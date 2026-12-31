// SPDX-License-Identifier: GPL-3.0-or-later
//! What whoever started us may do himself.
//!
//! The program has rights from its file that its caller may lack, and the caller chooses some paths by variables. Each of
//! them is used only for what the caller could do without us. The kernel answers that for the real user, whatever
//! rights the program has.

use std::{fs::File, io, os::fd::AsRawFd as _, path::Path, sync::Arc};

use rustix::fs::{Access, CWD, Mode, OFlags, access, open as open_file, openat};

/// Opens a file for reading.
pub fn open(path: &Path) -> io::Result<File> {
    // this looks at it and does nothing with it: to open a device can have effects, and a pipe would hold us
    let place = open_file(path, OFlags::PATH | OFlags::CLOEXEC, Mode::empty())?;
    let place = File::from(place);
    if !place.metadata()?.is_file() {
        return Err(io::Error::other("it is no ordinary file"));
    }
    // the very file that was looked at, whatever the path leads to by now
    let same = format!("/proc/self/fd/{}", place.as_raw_fd());
    access(&*same, Access::READ_OK)?;
    let flags = OFlags::RDONLY | OFlags::CLOEXEC;
    Ok(File::from(openat(CWD, &*same, flags, Mode::empty())?))
}

/// A directory that stays the same one, whatever its path leads to later.
#[derive(Clone, Debug)]
pub struct Directory {
    _open: Arc<File>,
    /// Leads to the directory in this process.
    pub path: String,
}

impl Directory {
    /// Only one where the caller could make a socket.
    pub fn open(path: &Path) -> io::Result<Self> {
        let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let open = File::from(open_file(path, flags, Mode::empty())?);
        let path = format!("/proc/self/fd/{}", open.as_raw_fd());
        access(&*path, Access::WRITE_OK | Access::EXEC_OK)?;
        Ok(Self {
            _open: Arc::new(open),
            path,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{io::Read as _, os::unix::fs::symlink};

    use super::*;

    #[test]
    fn only_ordinary_files_are_read() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("file");
        std::fs::write(&path, "text").unwrap();
        symlink(&path, directory.path().join("link")).unwrap();
        for name in ["file", "link"] {
            let mut text = String::new();
            let mut file = open(&directory.path().join(name)).unwrap();
            file.read_to_string(&mut text).unwrap();
            assert_eq!(text, "text");
        }
        assert!(open(directory.path()).is_err());
        assert!(open(Path::new("/dev/null")).is_err());
        assert!(open(&directory.path().join("none")).is_err());
    }

    #[test]
    fn a_directory_stays_the_same_one() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("run");
        assert!(Directory::open(&path).is_err());
        std::fs::create_dir(&path).unwrap();
        let directory = Directory::open(&path).unwrap();
        std::fs::rename(&path, root.path().join("moved")).unwrap();
        std::fs::write(&path, "").unwrap();
        assert!(Directory::open(&path).is_err());
        std::fs::write(format!("{}/file", directory.path), "").unwrap();
        assert!(root.path().join("moved/file").exists());
    }
}
