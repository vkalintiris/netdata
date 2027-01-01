// SPDX-License-Identifier: GPL-3.0-or-later
//! Who may use files and directories. What is made with an access list has it before anything is in it. Modes do nothing
//! here, and under `Program Files` every user can read what has no list of its own.

use std::ffi::c_void;
use std::fs::{self, File};
use std::io;
use std::os::windows::io::{HandleOrInvalid, OwnedHandle};
use std::path::Path;
use std::ptr;

use windows_sys::Win32::Foundation::{ERROR_SUCCESS, GENERIC_WRITE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1, SE_FILE_OBJECT,
    SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, GetFileSecurityW, GetSecurityDescriptorDacl,
    PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_NEW, CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE,
};

use super::check;
use super::text::{from_pointer, wide, wide_path};

/// Full access for SYSTEM, the administrators and the owner, and nothing that the directory would add.
const PRIVATE: &str = "D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;OW)";
/// [`PRIVATE`] for a directory: what is in it inherits the same.
const PRIVATE_DIRECTORY: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;OW)";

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
        Self::from_text(PRIVATE)
    }

    fn from_text(text: &str) -> io::Result<Self> {
        let text = wide(text)?;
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

    /// For a call that makes something, valid while `self` is borrowed.
    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.as_ptr(),
            bInheritHandle: 0,
        }
    }

    /// Its access list, valid while `self` is borrowed.
    fn list(&self) -> io::Result<*const ACL> {
        let (mut present, mut list, mut by_default) = (0, ptr::null_mut(), 0);
        // SAFETY: the descriptor is valid while `self` is borrowed, and there is room for all that comes back
        let result = unsafe {
            GetSecurityDescriptorDacl(
                self.as_ptr(),
                &raw mut present,
                &raw mut list,
                &raw mut by_default,
            )
        };
        match result {
            0 => Err(io::Error::last_os_error()),
            // without a list everybody would be let in
            _ if present == 0 || list.is_null() => Err(io::ErrorKind::InvalidData.into()),
            _ => Ok(list),
        }
    }

    /// Its access list in the form of [`PRIVATE`].
    fn to_text(&self) -> io::Result<String> {
        let mut text = ptr::null_mut();
        // SAFETY: the descriptor is valid while `self` is borrowed, and there is room for the pointer
        let result = unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                self.as_ptr(),
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &raw mut text,
                ptr::null_mut(),
            )
        };
        if result == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the text ends in zero, was allocated for us, and nobody has it after this
        unsafe {
            let access = from_pointer(text);
            LocalFree(text.cast());
            Ok(access)
        }
    }

    /// Makes a file with it and opens it for writing. It fails with `AlreadyExists` if there is something of this name.
    pub fn create_file(&self, path: &Path) -> io::Result<File> {
        let path = wide_path(path)?;
        let attributes = self.attributes();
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
    let mut attributes = descriptor.attributes();
    make((&raw mut attributes).cast())
}

/// Makes a directory that only SYSTEM, the administrators and its owner can use, also what is put into it later. It fails
/// with `AlreadyExists` if there is something of this name.
pub fn create_private_directory(path: &Path) -> io::Result<()> {
    let descriptor = Descriptor::from_text(PRIVATE_DIRECTORY)?;
    let path = wide_path(path)?;
    let attributes = descriptor.attributes();
    // SAFETY: the path ends in zero, and the descriptor is valid until the end of the function
    check(unsafe { CreateDirectoryW(path.as_ptr(), &raw const attributes) })
}

/// Takes from a file, or from a directory and what is in it, what the directory above lets others do. For what an agent
/// of C or an installer left. When nobody else has access already, nothing is done: Windows would go through all that is in
/// the directory.
pub fn make_private(path: &Path) -> io::Result<()> {
    // where an administrator moved it to, if this is a link
    let path = fs::canonicalize(path)?;
    if is_private(&Descriptor::of(&path)?.to_text()?) {
        return Ok(());
    }
    let access = if path.is_dir() {
        PRIVATE_DIRECTORY
    } else {
        PRIVATE
    };
    let descriptor = Descriptor::from_text(access)?;
    let name = wide_path(&path)?;
    // SAFETY: the name ends in zero, and the list lives as long as the descriptor; owner, group and audit are not set
    let result = unsafe {
        SetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            descriptor.list()?,
            ptr::null(),
        )
    };
    match result {
        ERROR_SUCCESS => Ok(()),
        error => Err(io::Error::from_raw_os_error(error.cast_signed())),
    }
}

/// Whether an access list in the form of [`PRIVATE`] inherits nothing, and allows something only to those of that one.
fn is_private(access: &str) -> bool {
    let Some((flags, entries)) = access.strip_prefix("D:").and_then(|a| a.split_once('(')) else {
        return false;
    };
    flags.contains('P')
        && entries
            .split_terminator(')')
            .filter_map(|entry| entry.rsplit_once(';'))
            .all(|(_, who)| ["SY", "BA", "OW"].contains(&who))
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
    use std::process::Command;

    use super::*;
    use crate::{Access, private_file, replace_file, write_private_file};

    fn access(path: &Path) -> String {
        Descriptor::of(path).unwrap().to_text().unwrap()
    }

    /// Whether only SYSTEM, the administrators and the owner can use it, also when it inherits that.
    fn is_closed(path: &Path) -> bool {
        let access = access(path);
        is_private(&access.replacen("D:", "D:P", 1))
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
        // `AI`, that Windows passed the entries on, is there or not, by where the directory is
        let access = |path| access(path).replacen("D:AI", "D:", 1);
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

    #[test]
    fn a_private_directory_is_private_from_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private");
        create_private_directory(&path).unwrap();
        assert_eq!(access(&path), PRIVATE_DIRECTORY);
        std::fs::write(path.join("token"), "t").unwrap();
        std::fs::create_dir(path.join("below")).unwrap();
        std::fs::write(path.join("below").join("token"), "t").unwrap();
        for name in ["token", "below", r"below\token"] {
            assert!(is_closed(&path.join(name)), "{name}");
        }
        let error = create_private_directory(&path).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    }

    #[test]
    fn what_is_made_private_inherits_nothing_and_passes_that_on() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old");
        std::fs::create_dir(&old).unwrap();
        for name in ["key", "replaced"] {
            std::fs::write(old.join(name), "secret").unwrap();
        }
        replace_file(&old.join("replaced"), b"secret", Access::Kept).unwrap();
        assert!(!is_closed(&old.join("key")));
        make_private(&old).unwrap();
        for path in [&old, &old.join("key"), &old.join("replaced")] {
            assert!(is_closed(path), "{}", access(path));
        }
        assert_eq!(std::fs::read(old.join("key")).unwrap(), b"secret");
        assert!(is_private(&access(&old)));
        // it inherits what nobody else may use, but still inherits
        assert!(!is_private(&access(&old.join("key"))));

        let file = dir.path().join("file");
        std::fs::write(&file, "").unwrap();
        make_private(&file).unwrap();
        // where the directory above inherits too, Windows adds the mark AI, which changes nothing for a protected list
        assert_eq!(access(&file).replacen("D:PAI", "D:P", 1), PRIVATE);
        let missing = make_private(&dir.path().join("missing")).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_directory_that_was_moved_behind_a_junction_is_made_private() {
        let dir = tempfile::tempdir().unwrap();
        let (moved, link) = (dir.path().join("moved"), dir.path().join("link"));
        std::fs::create_dir(&moved).unwrap();
        std::fs::write(moved.join("key"), "secret").unwrap();
        // a junction needs no right, unlike a symbolic link
        let made = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&link, &moved])
            .output()
            .unwrap();
        assert!(made.status.success());
        make_private(&link).unwrap();
        assert!(is_private(&access(&moved)) && is_closed(&moved.join("key")));
    }

    #[test]
    fn a_list_is_private_when_it_names_nobody_else() {
        assert!(is_private(PRIVATE) && is_private("D:PAI(A;OICI;FA;;;SY)"));
        for open in [
            "D:NO_ACCESS_CONTROL",
            "D:P(A;;FA;;;SY)(A;;FR;;;BU)",
            "D:AI(A;ID;FA;;;SY)",
            "D:P(A;;FA;;;S-1-5-21-1-2-3-1000)",
        ] {
            assert!(!is_private(open), "{open}");
        }
    }
}
