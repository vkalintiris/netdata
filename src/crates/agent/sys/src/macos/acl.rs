// SPDX-License-Identifier: GPL-3.0-or-later
//! Access lists, which can give more rights to a file than its mode shows.

use std::io;
use std::os::fd::{AsFd, AsRawFd};
use std::ptr;

use super::ffi;

/// An access list of ours.
struct List(ffi::Acl);

impl Drop for List {
    fn drop(&mut self) {
        // SAFETY: the library made it for us, and nobody else frees it
        unsafe { ffi::acl_free(self.0) };
    }
}

impl List {
    /// `None` when there is none.
    fn of(fd: impl AsFd) -> io::Result<Option<Self>> {
        // SAFETY: always safe to call; what it returns is ours
        let list = unsafe { ffi::acl_get_fd_np(fd.as_fd().as_raw_fd(), ffi::ACL_TYPE_EXTENDED) };
        if !list.is_null() {
            return Ok(Some(Self(list)));
        }
        match io::Error::last_os_error() {
            error if error.kind() == io::ErrorKind::NotFound => Ok(None),
            error => Err(error),
        }
    }

    /// Whether an entry gives something. Many directories of macOS have a list that only forbids their removal.
    fn allows(&self) -> bool {
        let mut which = ffi::ACL_FIRST_ENTRY;
        loop {
            let (mut entry, mut tag) = (ptr::null_mut(), 0);
            // SAFETY: the list is ours, and there is a place for the entry, which belongs to the list
            if unsafe { ffi::acl_get_entry(self.0, which, &raw mut entry) } != 0 {
                return false;
            }
            // SAFETY: the entry was just given to us, and there is a place for the number
            let result = unsafe { ffi::acl_get_tag_type(entry, &raw mut tag) };
            if result != 0 || tag != ffi::ACL_EXTENDED_DENY {
                return true;
            }
            which = ffi::ACL_NEXT_ENTRY;
        }
    }
}

/// Whether the access list of something open gives rights to somebody. Also when it cannot be read.
pub fn gives_rights(fd: impl AsFd) -> bool {
    match List::of(fd) {
        Ok(None) => false,
        Ok(Some(list)) => list.allows(),
        // such a file system has no lists
        Err(error) => error.kind() != io::ErrorKind::Unsupported,
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::process::Command;

    use super::*;

    #[test]
    fn only_a_list_that_allows_something_counts() {
        let dir = tempfile::tempdir().unwrap();
        let change = |what: &[&str]| {
            let chmod = Command::new("/bin/chmod")
                .args(what)
                .arg(dir.path())
                .status();
            assert!(chmod.unwrap().success());
        };
        let gives = || gives_rights(File::open(dir.path()).unwrap());
        assert!(!gives());
        change(&["+a", "everyone deny delete"]);
        assert!(!gives());
        change(&["+a", "everyone allow add_file"]);
        assert!(gives());
        change(&["-N"]);
        assert!(!gives());
        // what has no list for another reason than that there is none
        assert!(!gives_rights(File::open("/dev/null").unwrap()));
    }
}
