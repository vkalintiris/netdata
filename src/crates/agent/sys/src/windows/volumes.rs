// SPDX-License-Identifier: GPL-3.0-or-later
//! The volumes of the machine: where they are mounted, and how full they are.
//!
//! Every call here may hang, as on a share whose server is gone or on a broken disk: make them on a thread that others do
//! not wait for. No call lets Windows ask somebody at the screen for a disc.

use std::fs::File;
use std::path::Path;
use std::{io, ptr};

use windows_sys::Win32::Foundation::{
    ERROR_MORE_DATA, ERROR_NO_MORE_FILES, HANDLE, INVALID_HANDLE_VALUE, MAX_PATH,
};
use windows_sys::Win32::Storage::FileSystem::{
    FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetDiskFreeSpaceExW, GetDriveTypeW,
    GetVolumeInformationW, GetVolumeNameForVolumeMountPointW, GetVolumePathNamesForVolumeNameW,
    QueryDosDeviceW,
};
use windows_sys::Win32::System::Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SetThreadErrorMode};
use windows_sys::Win32::System::Ioctl::{GET_LENGTH_INFORMATION, IOCTL_DISK_GET_LENGTH_INFO};
use windows_sys::Win32::System::SystemServices::FILE_READ_ONLY_VOLUME;

use super::{
    check,
    devices::control,
    is,
    text::{until_zero, wide, wide_path},
};

const NAME: usize = MAX_PATH as usize + 1;

/// As long as it lives, a drive without a disc is an error for this thread and not a question at the screen.
struct NoQuestions {
    before: u32,
}

impl NoQuestions {
    fn new() -> Self {
        let mut before = 0;
        // SAFETY: there is room for the mode of before. Without success nothing changes
        unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, &raw mut before) };
        Self { before }
    }
}

impl Drop for NoQuestions {
    fn drop(&mut self) {
        // SAFETY: the mode of before is not asked for
        unsafe { SetThreadErrorMode(self.before, ptr::null_mut()) };
    }
}

/// The names of all volumes, mounted or not, as `\\?\Volume{...}\`. An error is the last item: there may be more volumes.
pub struct Volumes {
    search: HANDLE,
    next: Option<String>,
}

pub fn volumes() -> io::Result<Volumes> {
    let mut name = [0; NAME];
    // SAFETY: the length is that of the buffer
    let search = unsafe { FindFirstVolumeW(name.as_mut_ptr(), name.len() as u32) };
    if search == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(Volumes {
        search,
        next: Some(until_zero(&name)),
    })
}

impl Iterator for Volumes {
    type Item = io::Result<String>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(first) = self.next.take() {
            return Some(Ok(first));
        }
        if self.search == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut name = [0; NAME];
        // SAFETY: the search is open, and the length is that of the buffer
        let found = unsafe { FindNextVolumeW(self.search, name.as_mut_ptr(), name.len() as u32) };
        if let Err(error) = check(found) {
            self.close();
            let is_end = is(&error, ERROR_NO_MORE_FILES);
            return (!is_end).then_some(Err(error));
        }
        Some(Ok(until_zero(&name)))
    }
}

impl Volumes {
    fn close(&mut self) {
        if self.search != INVALID_HANDLE_VALUE {
            // SAFETY: the search is open, and is not used after this
            unsafe { FindVolumeClose(self.search) };
            self.search = INVALID_HANDLE_VALUE;
        }
    }
}

impl Drop for Volumes {
    fn drop(&mut self) {
        self.close();
    }
}

/// Where a volume of [`volumes`] is mounted: `C:\`, `C:\data\`. Empty when it is not.
pub fn paths_of_volume(volume: &str) -> io::Result<Vec<String>> {
    let volume = wide(volume)?;
    let mut paths = vec![0; 512];
    loop {
        let mut needed = 0;
        // SAFETY: the name ends in zero, and the length is that of the buffer
        let result = check(unsafe {
            GetVolumePathNamesForVolumeNameW(
                volume.as_ptr(),
                paths.as_mut_ptr(),
                paths.len() as u32,
                &raw mut needed,
            )
        });
        match result {
            Ok(()) => break,
            // somebody may mount it once more in between
            Err(error) if is(&error, ERROR_MORE_DATA) && needed as usize > paths.len() => {
                paths.resize(needed as usize, 0);
            }
            Err(error) => return Err(error),
        }
    }
    // each ends in zero, and an empty one is the end
    let paths = paths.split(|unit| *unit == 0);
    Ok(paths
        .take_while(|path| !path.is_empty())
        .map(String::from_utf16_lossy)
        .collect())
}

/// The name that the performance counters have for a volume of [`volumes`] without a letter: `HarddiskVolume3`.
pub fn device_of_volume(volume: &str) -> io::Result<String> {
    let name = volume.trim_start_matches(r"\\?\").trim_end_matches('\\');
    let name = wide(name)?;
    let mut target = [0; NAME];
    // SAFETY: the name ends in zero, and the length is that of the buffer
    let length =
        unsafe { QueryDosDeviceW(name.as_ptr(), target.as_mut_ptr(), target.len() as u32) };
    if length == 0 {
        return Err(io::Error::last_os_error());
    }
    let target = until_zero(&target);
    let device = target.rsplit('\\').next().unwrap_or_default();
    Ok(device.to_owned())
}

/// The name, as in [`volumes`], of what is mounted at a directory.
pub fn volume_at(path: &Path) -> io::Result<String> {
    let path = wide_path(&path.join(""))?;
    let mut name = [0; NAME];
    // SAFETY: the path ends in zero, and the length is that of the buffer
    check(unsafe {
        GetVolumeNameForVolumeMountPointW(path.as_ptr(), name.as_mut_ptr(), name.len() as u32)
    })?;
    Ok(until_zero(&name))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveKind {
    Unknown,
    /// Nothing is mounted there.
    NoRoot,
    Removable,
    Fixed,
    Remote,
    Optical,
    RamDisk,
}

/// What a volume is on, by the path where it is mounted. It does not wake the drive.
pub fn drive_kind(path: &Path) -> io::Result<DriveKind> {
    let path = wide_path(&path.join(""))?;
    // SAFETY: the path ends in zero
    Ok(match unsafe { GetDriveTypeW(path.as_ptr()) } {
        1 => DriveKind::NoRoot,
        2 => DriveKind::Removable,
        3 => DriveKind::Fixed,
        4 => DriveKind::Remote,
        5 => DriveKind::Optical,
        6 => DriveKind::RamDisk,
        _ => DriveKind::Unknown,
    })
}

/// In bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Space {
    /// For everybody: the quota of this user is left out.
    pub free: u64,
    pub total: u64,
}

/// How full the volume is that is mounted at a path.
pub fn volume_space(path: &Path) -> io::Result<Space> {
    let _quiet = NoQuestions::new();
    let path = wide_path(&path.join(""))?;
    let mut space = Space::default();
    // SAFETY: the path ends in zero, and there is room for both numbers; the third is not asked for
    check(unsafe {
        GetDiskFreeSpaceExW(
            path.as_ptr(),
            ptr::null_mut(),
            &raw mut space.total,
            &raw mut space.free,
        )
    })?;
    Ok(space)
}

/// The bytes of a volume with a letter, whatever is on it. Only who may read the volume is told: SYSTEM and administrators.
pub fn volume_length(letter: char) -> io::Result<u64> {
    let _quiet = NoQuestions::new();
    let volume = File::open(format!(r"\\.\{letter}:"))?;
    // SAFETY: the request takes nothing and gives this structure of one number
    let length: GET_LENGTH_INFORMATION =
        unsafe { control(&volume, IOCTL_DISK_GET_LENGTH_INFO, &()) }?;
    u64::try_from(length.Length).map_err(|_| io::ErrorKind::InvalidData.into())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileSystem {
    /// As Windows writes it: `NTFS`.
    pub name: String,
    pub serial: u32,
    pub is_read_only: bool,
}

/// The file system that is mounted at a path.
pub fn file_system(path: &Path) -> io::Result<FileSystem> {
    let _quiet = NoQuestions::new();
    let path = wide_path(&path.join(""))?;
    let mut name = [0; 64];
    let (mut serial, mut flags) = (0, 0);
    // SAFETY: the path ends in zero, the length is that of the buffer, and there is room for both numbers; the label and the
    // longest name of a file are not asked for
    check(unsafe {
        GetVolumeInformationW(
            path.as_ptr(),
            ptr::null_mut(),
            0,
            &raw mut serial,
            ptr::null_mut(),
            &raw mut flags,
            name.as_mut_ptr(),
            name.len() as u32,
        )
    })?;
    Ok(FileSystem {
        name: until_zero(&name),
        serial,
        is_read_only: flags & FILE_READ_ONLY_VOLUME != 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_volume_of_the_system_is_found() {
        let root = Path::new(r"C:\");
        let name = volume_at(root).unwrap();
        let all: Vec<_> = volumes().unwrap().map(Result::unwrap).collect();
        assert!(all.contains(&name), "{all:?}");
        let paths = paths_of_volume(&name).unwrap();
        assert!(paths.iter().any(|path| path == r"C:\"), "{paths:?}");
        let device = device_of_volume(&name).unwrap();
        assert!(device.starts_with("HarddiskVolume"), "{device}");

        assert_eq!(drive_kind(root).unwrap(), DriveKind::Fixed);
        let space = volume_space(root).unwrap();
        assert!(0 < space.free && space.free < space.total);
        let by_device = volume_space(Path::new(&format!(r"\\.\{device}\"))).unwrap();
        assert_eq!(by_device.total, space.total);
        // what the file system cannot use at the end is left out of its space
        assert!(volume_length('C').unwrap() >= space.total);
        let files = file_system(root).unwrap();
        assert_eq!((files.name.as_str(), files.is_read_only), ("NTFS", false));
    }

    #[test]
    fn what_is_not_there_is_an_error() {
        let nowhere = Path::new(r"C:\no such directory\");
        assert!(volume_space(nowhere).is_err());
        assert!(file_system(nowhere).is_err());
        assert!(volume_at(nowhere).is_err());
        assert!(device_of_volume(r"\\?\Volume{none}\").is_err());
        assert!(paths_of_volume(r"\\?\Volume{none}\").is_err());
    }
}
