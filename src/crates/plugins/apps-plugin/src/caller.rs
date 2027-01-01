// SPDX-License-Identifier: GPL-3.0-or-later
//! What whoever started us may do himself.
//!
//! The program has rights from its file that its caller may lack, and the caller chooses some paths by variables. Each of
//! them is used only for what the caller could do without us. The kernel answers that for the real user, whatever
//! rights the program has.

use std::{fs::File, io, path::Path, sync::Arc};

/// A directory that stays the same one, whatever its path leads to later.
#[derive(Clone, Debug)]
pub struct Directory {
    _open: Arc<File>,
    /// Leads to the directory in this process.
    pub path: String,
}

impl Directory {
    /// Only one where the caller could make a socket.
    #[cfg(not(target_os = "macos"))]
    pub fn open(path: &Path) -> io::Result<Self> {
        use std::os::fd::AsRawFd as _;

        use rustix::fs::{Access, Mode, OFlags, access, open};

        let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let open = File::from(open(path, flags, Mode::empty())?);
        let path = format!("/proc/self/fd/{}", open.as_raw_fd());
        access(&*path, Access::WRITE_OK | Access::EXEC_OK)?;
        Ok(Self {
            _open: Arc::new(open),
            path,
        })
    }

    /// macOS has no `O_PATH` to hold a directory with, and none of the services that would need one.
    #[cfg(target_os = "macos")]
    pub fn open(_path: &Path) -> io::Result<Self> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

// the path needs /proc, and only Linux has the services that use it
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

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
