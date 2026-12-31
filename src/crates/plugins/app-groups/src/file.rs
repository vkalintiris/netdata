// SPDX-License-Identifier: GPL-3.0-or-later
//! Opens files that whoever started us could read himself.
//!
//! The programs that read `apps_groups.conf` have rights from their file that their caller may lack, and the caller chooses
//! the path by a variable. The kernel answers for the real user, whatever rights the program has.

use std::{fs::File, io, path::Path};

use rustix::fs::{Access, Mode, OFlags, open as open_file};

/// Opens an ordinary file for reading.
pub fn open(path: &Path) -> io::Result<File> {
    // this looks at it and does nothing with it: to open a device can have effects, and a pipe would hold us
    let place = open_file(path, OFlags::PATH | OFlags::CLOEXEC, Mode::empty())?;
    let place = File::from(place);
    if !place.metadata()?.is_file() {
        return Err(io::Error::other("it is no ordinary file"));
    }
    read(&place)
}

/// The very file that was looked at, whatever the path leads to by now.
#[cfg(target_os = "linux")]
fn read(place: &File) -> io::Result<File> {
    use std::os::fd::AsRawFd as _;

    let same = format!("/proc/self/fd/{}", place.as_raw_fd());
    rustix::fs::access(&*same, Access::READ_OK)?;
    let flags = OFlags::RDONLY | OFlags::CLOEXEC;
    Ok(File::from(open_file(&*same, flags, Mode::empty())?))
}

/// The same, where no `/proc` leads to it but an empty path does.
#[cfg(target_os = "freebsd")]
fn read(place: &File) -> io::Result<File> {
    use rustix::fs::{AtFlags, accessat, openat};

    accessat(place, c"", Access::READ_OK, AtFlags::EMPTY_PATH)?;
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::EMPTY_PATH;
    Ok(File::from(openat(place, c"", flags, Mode::empty())?))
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
}
