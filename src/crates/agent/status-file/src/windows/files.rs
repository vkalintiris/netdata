// SPDX-License-Identifier: GPL-3.0-or-later
//! The files: how a copy is opened, and how one is written while the process dies.
//!
//! The usual calls of Windows translate the name of a file, in memory of the heap: a process that crashed inside of its
//! allocator would wait for ever. So the translation is done before, and the calls are those of the kernel.

use std::fs::{File, OpenOptions};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr;

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_CREATE, FILE_DELETE_ON_CLOSE, FILE_INFORMATION_CLASS, FILE_NON_DIRECTORY_FILE, FILE_OPEN,
    FILE_OPEN_REPARSE_POINT, FILE_RENAME_IGNORE_READONLY_ATTRIBUTE, FILE_RENAME_INFORMATION,
    FILE_RENAME_POSIX_SEMANTICS, FILE_RENAME_REPLACE_IF_EXISTS, FILE_SYNCHRONOUS_IO_NONALERT,
    FileRenameInformation, FileRenameInformationEx, NtCreateFile, NtSetInformationFile,
};
use windows_sys::Win32::Foundation::{
    HANDLE, NTSTATUS, OBJ_CASE_INSENSITIVE, STATUS_ACCESS_DENIED, STATUS_SHARING_VIOLATION,
    UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_WRITE,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FlushFileBuffers, SYNCHRONIZE, WriteFile,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::Threading::Sleep;

use crate::store::Locations;

impl Locations {
    /// The directories where the C daemon keeps its files. `root` is the one of the installation, which is `/` for C.
    pub fn new(varlib_dir: impl Into<PathBuf>, cache_dir: impl Into<PathBuf>, root: &Path) -> Self {
        Self {
            primary: varlib_dir.into(),
            fallbacks: vec![
                cache_dir.into(),
                root.join("tmp"),
                root.join("run"),
                root.join("var").join("run"),
            ],
            user: 0,
        }
    }
}

/// Opens a file, and not what a link in its place leads to. Who may write into the directories is decided by their access
/// lists: none is for everybody, as `/tmp` is on Unix.
pub(crate) fn open_copy(dir: &Path, filename: &str, _user: u32) -> Option<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dir.join(filename))
        .ok()
}

pub(crate) fn pause(ms: u8) {
    // SAFETY: always safe to call
    unsafe { Sleep(ms.into()) };
}

/// The name of a file as the kernel has it.
fn kernel_name(path: &Path) -> Option<Vec<u16>> {
    let path = std::path::absolute(path).ok()?;
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return None;
    };
    let (start, skipped) = match prefix.kind() {
        Prefix::Disk(_) => (r"\??\", 0),
        // `\\server\share`
        Prefix::UNC(..) => (r"\??\UNC\", 2),
        // `\\?\` or `\\.\`
        _ => (r"\??\", 4),
    };
    let name: Vec<u16> = start
        .encode_utf16()
        .chain(path.as_os_str().encode_wide().skip(skipped))
        .collect();
    // its length in bytes is a number of 16 bits
    (!name.contains(&0) && name.len() < usize::from(u16::MAX) / 2).then_some(name)
}

/// The order to take the place of `name`. Words, because the structure has to be aligned.
fn rename_order(name: &[u16], flags: u32) -> Vec<u64> {
    const NAME: usize = std::mem::offset_of!(FILE_RENAME_INFORMATION, FileName);
    const LENGTH: usize = std::mem::offset_of!(FILE_RENAME_INFORMATION, FileNameLength);
    let mut bytes = flags.to_ne_bytes().to_vec();
    // no directory: the name is a whole one
    bytes.resize(LENGTH, 0);
    bytes.extend((size_of_val(name) as u32).to_ne_bytes());
    bytes.resize(NAME, 0);
    bytes.extend(name.iter().flat_map(|unit| unit.to_ne_bytes()));
    bytes.resize(bytes.len().next_multiple_of(size_of::<u64>()), 0);
    let words = bytes.as_chunks().0.iter();
    words.map(|word| u64::from_ne_bytes(*word)).collect()
}

/// The names of a file that is replaced while the process dies, made before. All that it does then takes no memory and no
/// lock of the process.
pub(crate) struct CrashFile {
    temp: Vec<u16>,
    /// The ways to rename, the best first.
    renames: [(FILE_INFORMATION_CLASS, Vec<u64>); 2],
}

impl CrashFile {
    pub(crate) fn new(path: &Path) -> Option<Self> {
        let mut temp = path.as_os_str().to_owned();
        temp.push("-crash");
        let target = kernel_name(path)?;
        // the first replaces a file that somebody reads; old systems and some file systems know only the second
        let flags = FILE_RENAME_REPLACE_IF_EXISTS
            | FILE_RENAME_POSIX_SEMANTICS
            | FILE_RENAME_IGNORE_READONLY_ATTRIBUTE;
        Some(Self {
            temp: kernel_name(Path::new(&temp))?,
            renames: [
                (FileRenameInformationEx, rename_order(&target, flags)),
                (
                    FileRenameInformation,
                    rename_order(&target, FILE_RENAME_REPLACE_IF_EXISTS),
                ),
            ],
        })
    }

    fn open_temp(&self, access: u32, disposition: u32, options: u32) -> Option<OwnedHandle> {
        // `kernel_name` keeps it in the range
        let length = u16::try_from(size_of_val(self.temp.as_slice())).ok()?;
        let name = UNICODE_STRING {
            Length: length,
            MaximumLength: length,
            Buffer: self.temp.as_ptr().cast_mut(),
        };
        let attributes = OBJECT_ATTRIBUTES {
            Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: ptr::null_mut(),
            ObjectName: &raw const name,
            Attributes: OBJ_CASE_INSENSITIVE,
            SecurityDescriptor: ptr::null(),
            SecurityQualityOfService: ptr::null(),
        };
        let mut handle: HANDLE = ptr::null_mut();
        let mut done = IO_STATUS_BLOCK::default();
        // SAFETY: the name and the attributes live longer than the call, which only reads them, and there is room for the
        // handle and the result
        let status = unsafe {
            NtCreateFile(
                &raw mut handle,
                access | SYNCHRONIZE,
                &raw const attributes,
                &raw mut done,
                ptr::null(),
                FILE_ATTRIBUTE_NORMAL,
                FILE_SHARE_READ | FILE_SHARE_DELETE,
                disposition,
                options
                    | FILE_NON_DIRECTORY_FILE
                    | FILE_SYNCHRONOUS_IO_NONALERT
                    | FILE_OPEN_REPARSE_POINT,
                ptr::null(),
                0,
            )
        };
        // SAFETY: the call made the handle, and nobody else has it
        (status >= 0).then(|| unsafe { OwnedHandle::from_raw_handle(handle) })
    }

    /// Makes the file under its temporary name. What an interrupted save left there is removed, even a link.
    pub(crate) fn create(&self) -> Option<NewCrashFile<'_>> {
        drop(self.open_temp(DELETE, FILE_OPEN, FILE_DELETE_ON_CLOSE));
        Some(NewCrashFile {
            handle: self.open_temp(FILE_GENERIC_WRITE | DELETE, FILE_CREATE, 0)?,
            names: self,
        })
    }
}

/// A file that is being written.
pub(crate) struct NewCrashFile<'a> {
    handle: OwnedHandle,
    names: &'a CrashFile,
}

impl NewCrashFile<'_> {
    /// Whether it took all of it.
    pub(crate) fn write(&mut self, mut data: &[u8]) -> bool {
        while !data.is_empty() {
            let size = u32::try_from(data.len()).unwrap_or(u32::MAX);
            let mut written = 0;
            // SAFETY: the file is open, and the buffer has `size` bytes
            let result = unsafe {
                WriteFile(
                    self.handle.as_raw_handle(),
                    data.as_ptr(),
                    size,
                    &raw mut written,
                    ptr::null_mut(),
                )
            };
            if result == 0 || written == 0 {
                return false;
            }
            data = data.get(written as usize..).unwrap_or_default();
        }
        true
    }

    fn rename(&self, class: FILE_INFORMATION_CLASS, order: &[u64]) -> NTSTATUS {
        let mut done = IO_STATUS_BLOCK::default();
        // SAFETY: the file is open, and `order` has the structure that belongs to both classes, with the name behind it
        unsafe {
            NtSetInformationFile(
                self.handle.as_raw_handle(),
                &raw mut done,
                order.as_ptr().cast(),
                size_of_val(order) as u32,
                class,
            )
        }
    }

    /// Syncs it and puts it in the place of the old one. That one can be open for a moment, in a virus scanner for example:
    /// then it is tried again, for half a second.
    pub(crate) fn replace(self) -> bool {
        const TRIES: u32 = 20;
        const PAUSE_MS: u8 = 25;
        // an unsynced file is better than none
        // SAFETY: the file is open
        let _ = unsafe { FlushFileBuffers(self.handle.as_raw_handle()) };
        for _ in 0..TRIES {
            let mut is_busy = false;
            for (class, order) in &self.names.renames {
                match self.rename(*class, order) {
                    0.. => return true,
                    STATUS_ACCESS_DENIED | STATUS_SHARING_VIOLATION => is_busy = true,
                    _ => {}
                }
            }
            if !is_busy {
                return false;
            }
            pause(PAUSE_MS);
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(path: &str) -> String {
        String::from_utf16(&kernel_name(Path::new(path)).unwrap()).unwrap()
    }

    #[test]
    fn names_are_those_of_the_kernel() {
        assert_eq!(name(r"C:\a b\c"), r"\??\C:\a b\c");
        assert_eq!(name("C:/a/../b"), r"\??\C:\b");
        assert_eq!(name(r"\\server\share\a"), r"\??\UNC\server\share\a");
        assert_eq!(name(r"\\?\C:\a"), r"\??\C:\a");
    }

    #[test]
    fn a_file_is_replaced_while_others_read_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fil\u{e9}");
        std::fs::write(&path, "old").unwrap();
        let reader = File::open(&path).unwrap();
        std::fs::write(dir.path().join("fil\u{e9}-crash"), "a leftover").unwrap();
        let file = CrashFile::new(&path).unwrap();
        let mut new = file.create().unwrap();
        assert!(new.write(b"new"));
        assert!(new.replace());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        drop(reader);
    }
}
