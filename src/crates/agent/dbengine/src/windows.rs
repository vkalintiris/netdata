// SPDX-License-Identifier: GPL-3.0-or-later
//! How files are opened, read and made durable on Windows. `unix.rs` has the same names.
//!
//! The standard library lets others read, write, rename and delete each file that it opens. So rotation can delete a file
//! while a query reads it.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::Path;
use std::ptr;
use std::thread::sleep;
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    ERROR_HANDLE_EOF, ERROR_IO_PENDING, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION,
    STATUS_PENDING, WIN32_ERROR,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_NO_BUFFERING, FILE_FLAG_OVERLAPPED, ReadFile,
};
use windows_sys::Win32::System::IO::{
    GetOverlappedResult, OVERLAPPED, OVERLAPPED_0, OVERLAPPED_0_0,
};
use windows_sys::Win32::System::Threading::CreateEventW;

/// Opens a file that one thread uses at a time. `direct` goes around the cache of the system, as the C daemon does here too:
/// the engine has a cache of its own, and would keep everything twice. Offsets, lengths and addresses must then be
/// multiples of the sector size, at most 4096 on disks that Windows supports; the blocks of this crate are. A file system
/// that cannot do it answers with `InvalidInput`. Who may use a new file is what the directory says.
pub fn open(options: &OpenOptions, path: &Path, direct: bool) -> io::Result<File> {
    open_with(options, path, unbuffered(direct))
}

fn unbuffered(direct: bool) -> u32 {
    if direct { FILE_FLAG_NO_BUFFERING } else { 0 }
}

/// Backup programs and virus scanners may keep others away from a file for a moment. At the start that would hide its
/// samples until the next one, so it is tried again for half a second.
fn open_with(options: &OpenOptions, path: &Path, flags: u32) -> io::Result<File> {
    const PAUSES_MS: [u64; 5] = [10, 30, 60, 150, 250];
    let mut options = options.clone();
    options.custom_flags(flags);
    let mut result = options.open(path);
    for pause in PAUSES_MS {
        if !result.as_ref().is_err_and(is_held) {
            break;
        }
        sleep(Duration::from_millis(pause));
        result = options.open(path);
    }
    result
}

fn is(error: &io::Error, code: WIN32_ERROR) -> bool {
    error.raw_os_error() == Some(code.cast_signed())
}

/// Whether another program has it open and shares it with nobody.
fn is_held(error: &io::Error) -> bool {
    is(error, ERROR_SHARING_VIOLATION) || is(error, ERROR_LOCK_VIOLATION)
}

/// A file that many threads read at the same time.
///
/// On an ordinary handle Windows does one read after the other, so the queries of one datafile would wait for each other.
/// This one is opened for overlapped reads, which run side by side; each thread waits for its own. The functions of the
/// standard library must not read from such a handle: they would end the process.
#[derive(Debug)]
pub struct SharedFile(File);

impl SharedFile {
    /// As [`open`].
    pub fn open(options: &OpenOptions, path: &Path, direct: bool) -> io::Result<Self> {
        open_with(options, path, FILE_FLAG_OVERLAPPED | unbuffered(direct)).map(Self)
    }

    /// For its metadata. It is read with [`Self::read_at`].
    pub fn file(&self) -> &File {
        &self.0
    }

    /// Reads once at `offset`. It can be less than asked for; zero is the end of the file.
    pub fn read_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
        /// More is read by the next call. Without the cache of the system it must be whole blocks.
        const MOST: usize = 1 << 30;
        let file = self.0.as_raw_handle();
        // without an event of its own, the end of any read of this file would wake all that wait
        let done = new_event()?;
        let mut state = OVERLAPPED {
            Anonymous: OVERLAPPED_0 {
                Anonymous: OVERLAPPED_0_0 {
                    Offset: offset as u32,
                    OffsetHigh: (offset >> 32) as u32,
                },
            },
            hEvent: done.as_raw_handle(),
            ..OVERLAPPED::default()
        };
        let length = buffer.len().min(MOST) as u32;
        let state = &raw mut state;
        let mut read = 0;
        // SAFETY: the handle and the event are open, and the buffer has room for `length` bytes. Windows writes to the
        // buffer and to `state` until the read has ended, and both stay where they are until then: `wait` returns after it.
        let result = unsafe {
            let started = ReadFile(file, buffer.as_mut_ptr(), length, ptr::null_mut(), state);
            match result_of(started) {
                // one that is refused, also at the end of the file, has not begun; `state` says for ever that it runs
                Err(error) if !is(&error, ERROR_IO_PENDING) => Err(error),
                _ => wait(file, state, &mut read),
            }
        };
        match result {
            Ok(()) => Ok(read as usize),
            Err(error) if is(&error, ERROR_HANDLE_EOF) => Ok(0),
            Err(error) => Err(error),
        }
    }
}

/// Waits for the end of a read that has begun, and says how much it has read.
///
/// # Safety
/// `state` is that of a read of `file`, with an event of its own.
unsafe fn wait(file: RawHandle, state: *mut OVERLAPPED, read: &mut u32) -> io::Result<()> {
    // SAFETY: as the caller says
    unsafe {
        let result = result_of(GetOverlappedResult(file, state, read, 1));
        if (&raw const (*state).Internal).read_volatile() == STATUS_PENDING as usize {
            // the wait has failed, which it does not with an event that is open: this memory can never be used again
            std::process::abort();
        }
        result
    }
}

/// What a function of Windows says that answers zero when it fails.
fn result_of(answer: i32) -> io::Result<()> {
    match answer {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// An event that has not happened, and stays when it has.
fn new_event() -> io::Result<OwnedHandle> {
    // SAFETY: no rights and no name are given, so there is nothing to point to. The handle that comes back is ours alone.
    unsafe {
        let event = CreateEventW(ptr::null(), 1, 0, ptr::null());
        match event.is_null() {
            true => Err(io::Error::last_os_error()),
            false => Ok(OwnedHandle::from_raw_handle(event)),
        }
    }
}

/// Makes a directory with the rights that the one above it gives.
pub fn create_directory(path: &Path) -> io::Result<()> {
    fs::create_dir(path)
}

/// Returns when the disk has the file with its size, so that a loss of power takes only what came later. The C daemon does
/// it on Windows only.
pub fn sync(file: &File) -> io::Result<()> {
    file.sync_data()
}

/// Whether the agent itself has put this file into the directory, beside those of the database: the one of
/// [`nd_sys::DirLock`].
pub fn is_known(name: &str) -> bool {
    name == ".lock"
}

#[cfg(test)]
pub mod testing {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;

    use windows_sys::Win32::Foundation::{ERROR_DISK_FULL, ERROR_IO_DEVICE};
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;

    use super::*;

    /// Error numbers of the system.
    pub const DISK_BROKEN: i32 = ERROR_IO_DEVICE.cast_signed();
    pub const DISK_FULL: i32 = ERROR_DISK_FULL.cast_signed();

    /// The path of an open file, in the form of [`fs::canonicalize`].
    pub fn path_of(file: &File) -> Option<PathBuf> {
        let mut path = [0; 1024];
        // SAFETY: the handle is open, and the length is that of the array
        let length = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                path.as_mut_ptr(),
                path.len() as u32,
                0,
            )
        };
        let path = path
            .get(..length as usize)
            .filter(|path| !path.is_empty())?;
        Some(OsString::from_wide(path).into())
    }
}

#[cfg(test)]
mod tests {
    use std::os::windows::fs::OpenOptionsExt;
    use std::time::Instant;

    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

    use super::*;
    use crate::format::{Extents, FileKind, TierDir};

    #[test]
    fn a_file_that_another_program_holds_is_waited_for() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("file");
        fs::write(&path, "x").unwrap();
        let mut options = OpenOptions::new();
        options.read(true);
        let hold = || options.clone().share_mode(0).open(&path).unwrap();
        let held = hold();
        let start = Instant::now();
        let error = open(&options, &path, false).unwrap_err();
        assert!(is_held(&error) && start.elapsed() >= Duration::from_millis(500));
        std::thread::scope(|scope| {
            scope.spawn(move || {
                sleep(Duration::from_millis(50));
                drop(held);
            });
            assert!(SharedFile::open(&options, &path, true).is_ok());
        });
    }
    /// So do programs that copy files.
    #[test]
    fn a_datafile_that_another_program_keeps_from_being_written_is_read() {
        let temp = tempfile::tempdir().unwrap();
        let dir = TierDir::new(temp.path(), true);
        let path = dir.file(FileKind::Datafile, 1);
        fs::write(&path, [7; 2 * BLOCK]).unwrap();
        let mut options = OpenOptions::new();
        options.read(true).share_mode(FILE_SHARE_READ);
        let _held = options.open(&path).unwrap();
        let extent = Extents::open(&dir, 1).unwrap().read(BLOCK as u64, 100);
        assert_eq!(extent.unwrap(), [7; 100]);
    }

    const BLOCK: usize = 4096;

    /// Blocks at an address that a read without the cache of the system accepts.
    fn aligned(length: usize) -> (Vec<u8>, usize) {
        let space = vec![0; length + BLOCK];
        let start = space.as_ptr().align_offset(BLOCK);
        (space, start)
    }

    #[test]
    fn the_end_of_a_file_and_refused_reads_are_answers() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("file");
        fs::write(&path, vec![7; 2 * BLOCK + 100]).unwrap();
        let mut options = OpenOptions::new();
        options.read(true);
        for direct in [false, true] {
            let file = SharedFile::open(&options, &path, direct).unwrap();
            let (mut space, start) = aligned(4 * BLOCK);
            let buffer = &mut space[start..start + 4 * BLOCK];
            let mut read = |offset| file.read_at(buffer, offset).unwrap();
            assert_eq!(read(0), 2 * BLOCK + 100);
            assert_eq!(read(2 * BLOCK as u64), 100);
            assert_eq!(read(3 * BLOCK as u64), 0);
            assert_eq!(read(1 << 40), 0);
        }
        // neither the place nor the length is that of blocks
        let file = SharedFile::open(&options, &path, true).unwrap();
        let error = file.read_at(&mut [0; 100], 1).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        // and one that may not be read
        let file = SharedFile::open(OpenOptions::new().write(true), &path, false).unwrap();
        let error = file.read_at(&mut [0; 100], 0).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn threads_that_share_a_file_get_their_own_blocks_while_it_is_deleted() {
        const BLOCKS: usize = 256;
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("file");
        let content: Vec<_> = (0..BLOCKS).flat_map(|n| [n as u8; BLOCK]).collect();
        fs::write(&path, content).unwrap();
        let mut options = OpenOptions::new();
        options.read(true);
        for direct in [false, true] {
            let file = SharedFile::open(&options, &path, direct).unwrap();
            std::thread::scope(|scope| {
                for thread in 0..8 {
                    let file = &file;
                    scope.spawn(move || {
                        let (mut space, start) = aligned(BLOCK);
                        let buffer = &mut space[start..start + BLOCK];
                        for n in 0..1000 {
                            let block = (n * 31 + thread * 97) % BLOCKS;
                            let read = file.read_at(buffer, (block * BLOCK) as u64).unwrap();
                            assert_eq!(read, BLOCK);
                            assert!(buffer.iter().all(|&byte| byte == block as u8));
                        }
                    });
                }
                if direct {
                    fs::remove_file(&path).unwrap();
                    // its name is free at once, for a file of the same name too
                    fs::write(&path, "new").unwrap();
                }
            });
        }
    }
}
