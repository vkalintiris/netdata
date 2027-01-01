// SPDX-License-Identifier: GPL-3.0-or-later
//! Files that are made with an access list, so that they have it before anything is in them.

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::windows::io::{HandleOrInvalid, OwnedHandle};
use std::path::Path;
use std::ptr;

use windows_sys::Win32::Foundation::{GENERIC_WRITE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetFileSecurityW, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE,
};

use super::text::{wide, wide_path};

/// Full access for SYSTEM, the administrators and the owner, and nothing that the directory would add.
const PRIVATE: &str = "D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;OW)";

/// Who may do what with a file, in the form in which Windows keeps it.
pub(crate) struct Descriptor(Memory);

enum Memory {
    OfWindows(PSECURITY_DESCRIPTOR),
    /// Its numbers are aligned.
    Ours(Vec<u32>),
}

impl Descriptor {
    /// Only for SYSTEM, the administrators and the owner.
    pub fn private() -> io::Result<Self> {
        let text = wide(PRIVATE)?;
        let mut descriptor = ptr::null_mut();
        // SAFETY: the text ends in zero, and there is room for the pointer
        let result = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &raw mut descriptor,
                ptr::null_mut(),
            )
        };
        match result {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(Self(Memory::OfWindows(descriptor))),
        }
    }

    /// That of a file.
    pub fn of(path: &Path) -> io::Result<Self> {
        let path = wide_path(path)?;
        let mut words: Vec<u32> = Vec::new();
        loop {
            let size = u32::try_from(size_of_val(words.as_slice())).unwrap_or(u32::MAX);
            let mut needed = 0;
            // SAFETY: the path ends in zero, and the buffer has `size` bytes
            let result = unsafe {
                GetFileSecurityW(
                    path.as_ptr(),
                    DACL_SECURITY_INFORMATION,
                    words.as_mut_ptr().cast(),
                    size,
                    &raw mut needed,
                )
            };
            if result != 0 {
                return Ok(Self(Memory::Ours(words)));
            }
            let error = io::Error::last_os_error();
            if needed <= size {
                return Err(error);
            }
            words.resize((needed as usize).div_ceil(size_of::<u32>()), 0);
        }
    }

    fn as_ptr(&self) -> PSECURITY_DESCRIPTOR {
        match &self.0 {
            Memory::OfWindows(descriptor) => *descriptor,
            Memory::Ours(words) => words.as_ptr().cast_mut().cast(),
        }
    }

    /// Makes a file with it and opens it for writing. It fails with `AlreadyExists` if there is something of this name.
    pub fn create_file(&self, path: &Path) -> io::Result<File> {
        let path = wide_path(path)?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.as_ptr(),
            bInheritHandle: 0,
        };
        // SAFETY: the path ends in zero, the descriptor is valid while `self` is borrowed, and the new handle is nobody else's
        let handle = unsafe {
            HandleOrInvalid::from_raw_handle(CreateFileW(
                path.as_ptr(),
                GENERIC_WRITE,
                // as the standard library does it
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                &raw const attributes,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
            ))
        };
        let handle = OwnedHandle::try_from(handle).map_err(|_| io::Error::last_os_error())?;
        Ok(handle.into())
    }
}

/// Calls `make` with the `SECURITY_ATTRIBUTES` for something new that only SYSTEM, the administrators and its owner may use,
/// such as a named pipe. They are gone after the call.
pub fn with_private_access<T>(make: impl FnOnce(*mut c_void) -> io::Result<T>) -> io::Result<T> {
    let descriptor = Descriptor::private()?;
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.as_ptr(),
        bInheritHandle: 0,
    };
    make((&raw mut attributes).cast())
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        if let Memory::OfWindows(descriptor) = self.0 {
            // SAFETY: the conversion allocated it for us, and nobody has it after this
            unsafe { LocalFree(descriptor) };
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use windows_sys::Win32::Security::Authorization::ConvertSecurityDescriptorToStringSecurityDescriptorW;

    use super::*;
    use crate::windows::text::from_pointer;
    use crate::{Access, private_file, replace_file, write_private_file};

    fn access(path: &Path) -> String {
        let descriptor = Descriptor::of(path).unwrap();
        let mut text = ptr::null_mut();
        // SAFETY: the descriptor is valid, and there is room for the pointer
        let result = unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor.as_ptr(),
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &raw mut text,
                ptr::null_mut(),
            )
        };
        assert_ne!(result, 0);
        // SAFETY: the text ends in zero, and only this has it
        unsafe {
            let access = from_pointer(text);
            LocalFree(text.cast());
            access
        }
    }

    #[test]
    fn a_private_file_inherits_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        private_file(&at("key")).unwrap().write_all(b"x").unwrap();
        assert_eq!(access(&at("key")), PRIVATE);
        // the one who made it can read it, whoever that is
        assert_eq!(std::fs::read(at("key")).unwrap(), b"x");
        let error = private_file(&at("key")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        std::fs::write(at("usual"), "").unwrap();
        assert_ne!(access(&at("usual")), PRIVATE);
        write_private_file(&at("usual"), b"secret").unwrap();
        assert_eq!(access(&at("usual")), PRIVATE);
    }

    #[test]
    fn a_replaced_file_has_the_access_that_was_asked_for() {
        let dir = tempfile::tempdir().unwrap();
        let (path, other) = (dir.path().join("file"), dir.path().join("other"));
        std::fs::write(&other, "").unwrap();
        let usual = access(&other);
        for (asked, expected) in [
            (Access::Kept, usual.as_str()),
            (Access::GroupReads, PRIVATE),
            (Access::Kept, PRIVATE),
            (Access::EverybodyReads, &usual),
            (Access::Kept, &usual),
            (Access::Usual, &usual),
        ] {
            replace_file(&path, b"new", asked).unwrap();
            assert_eq!(access(&path), expected, "{asked:?}");
        }
    }
}
