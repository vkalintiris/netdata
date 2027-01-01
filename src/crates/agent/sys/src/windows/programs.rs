// SPDX-License-Identifier: GPL-3.0-or-later
//! The files of programs, and how they describe themselves.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::{io, ptr};

use windows_sys::Win32::Foundation::{
    ERROR_RESOURCE_DATA_NOT_FOUND, ERROR_RESOURCE_NAME_NOT_FOUND, ERROR_RESOURCE_TYPE_NOT_FOUND,
};
use windows_sys::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows_sys::Win32::System::Threading::QueryFullProcessImageNameW;

use super::processes::open;
use super::text::{until_zero, wide, wide_path};

/// The file of the program that a process runs. Processes of other users need [`super::enable_debug_privilege`], and
/// the kernel has none.
pub fn process_path(process: u32) -> io::Result<PathBuf> {
    let process = open(process)?;
    // the longest path of Windows
    let mut path = vec![0u16; 32768];
    let mut length = path.len() as u32;
    // SAFETY: the process is open, and the buffer has room for `length` characters
    let result = unsafe {
        QueryFullProcessImageNameW(
            process.as_raw_handle(),
            0,
            path.as_mut_ptr(),
            &raw mut length,
        )
    };
    if result == 0 {
        return Err(io::Error::last_os_error());
    }
    let path = path.get(..length as usize).unwrap_or_default();
    Ok(OsString::from_wide(path).into())
}

/// What a program says about itself in its resource `FileDescription`: in English if it can, else in the first language that
/// has a text. `None` when it says nothing. It reads the file, which can lie on a share that does not answer.
pub fn file_description(path: &Path) -> io::Result<Option<String>> {
    let Some(resource) = Resource::of(path)? else {
        return Ok(None);
    };
    // English of the United States, in UTF-16
    const ENGLISH: (u16, u16) = (0x0409, 0x04b0);
    let description = |(language, page)| {
        let name = format!(r"\StringFileInfo\{language:04X}{page:04X}\FileDescription");
        let text = until_zero(&resource.value(&name)?);
        (!text.is_empty()).then_some(text)
    };
    Ok(description(ENGLISH).or_else(|| {
        let languages = resource.value(r"\VarFileInfo\Translation")?;
        let (pairs, _) = languages.as_chunks();
        pairs
            .iter()
            .find_map(|[language, page]| description((*language, *page)))
    }))
}

/// The resource of a file about its version.
struct Resource(Vec<u16>);

impl Resource {
    /// `None` when the file has none.
    fn of(path: &Path) -> io::Result<Option<Self>> {
        const LARGEST: u32 = 16 << 20;
        let path = wide_path(path)?;
        // SAFETY: the path ends in zero, and the second argument is not used any more
        let size = unsafe { GetFileVersionInfoSizeW(path.as_ptr(), ptr::null_mut()) };
        if size == 0 {
            let error = io::Error::last_os_error();
            let code = error.raw_os_error().unwrap_or(0).cast_unsigned();
            return match code {
                ERROR_RESOURCE_DATA_NOT_FOUND
                | ERROR_RESOURCE_NAME_NOT_FOUND
                | ERROR_RESOURCE_TYPE_NOT_FOUND => Ok(None),
                _ => Err(error),
            };
        }
        if size > LARGEST {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        let mut units = vec![0u16; (size as usize).div_ceil(size_of::<u16>())];
        // SAFETY: the path ends in zero, and the buffer has `size` bytes
        match unsafe { GetFileVersionInfoW(path.as_ptr(), 0, size, units.as_mut_ptr().cast()) } {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(Some(Self(units))),
        }
    }

    /// A value, and for one that is no text more than that: its length is then in bytes, and here taken as units. It is never
    /// more than the resource has, whatever length the file gives.
    fn value(&self, name: &str) -> Option<Vec<u16>> {
        let name = wide(name).ok()?;
        let (mut value, mut length) = (ptr::null_mut(), 0);
        // SAFETY: the resource is as the call above made it, the name ends in zero, and there is room for the results
        let found = unsafe {
            VerQueryValueW(
                self.0.as_ptr().cast(),
                name.as_ptr(),
                &raw mut value,
                &raw mut length,
            )
        };
        if found == 0 {
            return None;
        }
        let start = value.addr().checked_sub(self.0.as_ptr().addr())? / size_of::<u16>();
        let units = self.0.get(start..)?.iter().take(length as usize);
        Some(units.copied().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_describe_themselves() {
        let own = process_path(std::process::id()).unwrap();
        assert_eq!(own, std::env::current_exe().unwrap());
        assert_eq!(file_description(&own).unwrap(), None);
        assert!(process_path(u32::MAX - 1).is_err());

        let windows = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        let shell = file_description(&windows.join(r"System32\cmd.exe")).unwrap();
        assert!(shell.is_some_and(|text| text.contains("Windows")));
        // no program at all
        let text = tempfile::NamedTempFile::new().unwrap();
        assert!(!matches!(file_description(text.path()), Ok(Some(_))));
        assert!(file_description(&windows.join("no such file")).is_err());
    }
}
