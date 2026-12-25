//! Storage for journal files. A write through a shared mapping of a block
//! without storage raises SIGBUS when the file system is full, so the writer
//! takes the space while an error can still be returned.

use std::fs::File;
use std::io;
#[cfg(unix)]
use std::os::unix::fs::FileExt;
#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "freebsd",
    target_os = "macos",
    target_os = "ios"
))]
use std::os::unix::io::AsRawFd;

#[cfg(unix)]
const RESERVATION_CHUNK: usize = 256 * 1024;

#[cfg(test)]
thread_local! {
    /// Lets a test decide which reservations a full disk refuses.
    pub(super) static REFUSE_RESERVATION: std::cell::RefCell<Option<Box<dyn FnMut() -> bool>>> =
        const { std::cell::RefCell::new(None) };
}

/// Gives every block of `[from, to)` storage, keeps the bytes that are already
/// there, and extends the file to `to` bytes if it is shorter. On failure the
/// file keeps its size. NTFS allocates when a file is extended, so other
/// platforms only extend.
pub(super) fn reserve_file_space(file: &File, from: u64, to: u64) -> io::Result<()> {
    #[cfg(test)]
    if REFUSE_RESERVATION.with(|refuse| refuse.borrow_mut().as_mut().is_some_and(|refuse| refuse()))
    {
        return Err(io::ErrorKind::StorageFull.into());
    }
    let size = file.metadata()?.len();
    #[cfg(unix)]
    if from < size {
        let end = to.min(size);
        match allocate_existing_range(file, from, end) {
            Err(error) if allocation_unsupported(&error) => back_existing_range(file, from, end)?,
            result => result?,
        }
    }
    if to <= size {
        return Ok(());
    }
    let result = extend(file, from.max(size), to);
    if result.is_err() {
        // Give back what a partial allocation took. The error to report is the
        // allocation's; a file that stays longer than its arena is valid.
        let _ = file.set_len(size);
    }
    result
}

fn extend(file: &File, from: u64, to: u64) -> io::Result<()> {
    #[cfg(unix)]
    match allocate_new_range(file, from, to) {
        Err(error) if allocation_unsupported(&error) => write_zeros(file, from, to)?,
        result => result?,
    }
    #[cfg(not(unix))]
    let _ = from;
    file.set_len(to)
}

/// What file systems without preallocation return: ZFS on FreeBSD EINVAL, NFS
/// before 4.2 and some FUSE file systems EOPNOTSUPP. Old kernels return ENOSYS,
/// and a seccomp filter returns ENOSYS or EPERM.
#[cfg(unix)]
fn allocation_unsupported(error: &io::Error) -> bool {
    error.raw_os_error().is_some_and(|code| {
        code == libc::EOPNOTSUPP
            || code == libc::ENOTSUP
            || code == libc::ENOSYS
            || code == libc::EINVAL
            || code == libc::EPERM
    })
}

#[cfg(all(
    unix,
    not(any(target_os = "linux", target_os = "android", target_os = "freebsd"))
))]
fn unsupported() -> io::Error {
    io::Error::from_raw_os_error(libc::EOPNOTSUPP)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn fallocate(file: &File, mode: libc::c_int, from: u64, to: u64) -> io::Result<()> {
    let length = (to - from) as i64;
    loop {
        // SAFETY: fallocate takes no pointers, and the borrowed File keeps the
        // descriptor open for the call.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let result = unsafe { libc::fallocate64(file.as_raw_fd(), mode, from as i64, length) };
        if result == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn allocate_existing_range(file: &File, from: u64, to: u64) -> io::Result<()> {
    fallocate(file, 0, from, to)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn allocate_new_range(file: &File, from: u64, to: u64) -> io::Result<()> {
    fallocate(file, 0, from, to)
}

#[cfg(target_os = "freebsd")]
fn allocate_existing_range(file: &File, from: u64, to: u64) -> io::Result<()> {
    allocate_new_range(file, from, to)
}

#[cfg(target_os = "freebsd")]
fn allocate_new_range(file: &File, from: u64, to: u64) -> io::Result<()> {
    loop {
        // The result is the error number; errno is not set.
        // SAFETY: posix_fallocate takes no pointers, and the borrowed File
        // keeps the descriptor open for the call.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        match unsafe { libc::posix_fallocate(file.as_raw_fd(), from as i64, (to - from) as i64) } {
            0 => return Ok(()),
            libc::EINTR => {}
            code => return Err(io::Error::from_raw_os_error(code)),
        }
    }
}

#[cfg(all(
    unix,
    not(any(target_os = "linux", target_os = "android", target_os = "freebsd"))
))]
fn allocate_existing_range(_file: &File, _from: u64, _to: u64) -> io::Result<()> {
    Err(unsupported())
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
fn allocate_new_range(file: &File, from: u64, to: u64) -> io::Result<()> {
    // Counted from the physical end of the file; set_len then uses the blocks.
    let mut store = libc::fstore_t {
        fst_flags: libc::F_ALLOCATEALL,
        fst_posmode: libc::F_PEOFPOSMODE,
        fst_offset: 0,
        fst_length: (to - from) as i64,
        fst_bytesalloc: 0,
    };
    loop {
        // SAFETY: store is an initialized fstore_t that outlives the call, and
        // the borrowed File keeps the descriptor open.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let result = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_PREALLOCATE, &mut store) };
        if result != -1 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

#[cfg(all(
    unix,
    not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "macos",
        target_os = "ios"
    ))
))]
fn allocate_new_range(_file: &File, _from: u64, _to: u64) -> io::Result<()> {
    Err(unsupported())
}

/// A file system may report the whole file as data even when it has holes.
/// Under the single-writer contract we can back every block before mapping
/// by writing its original contents, including zeros read from holes.
#[cfg(unix)]
fn back_existing_range(file: &File, mut from: u64, to: u64) -> io::Result<()> {
    let mut buffer = vec![0u8; (to - from).min(RESERVATION_CHUNK as u64) as usize];
    while from < to {
        let length = (buffer.len() as u64).min(to - from) as usize;
        file.read_exact_at(&mut buffer[..length], from)?;
        file.write_all_at(&buffer[..length], from)?;
        from += length as u64;
    }
    Ok(())
}

#[cfg(unix)]
fn write_zeros(file: &File, mut from: u64, to: u64) -> io::Result<()> {
    let zeros = vec![0u8; (to - from).min(RESERVATION_CHUNK as u64) as usize];
    while from < to {
        let length = (zeros.len() as u64).min(to - from);
        file.write_all_at(&zeros[..length as usize], from)?;
        from += length;
    }
    Ok(())
}

/// Returns the storage of `[from, to)` to the file system without changing the
/// file size. Best effort: the space only stays in use when it fails.
pub(super) fn release_file_space(file: &File, from: u64, to: u64) {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    if from < to {
        let _ = fallocate(
            file,
            libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE,
            from,
            to,
        );
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let _ = (file, from, to);
}

/// Returns the storage of the zeros at the end of a file that takes no more entries. A crash can
/// leave data after the last object that the header counts, so only the bytes themselves tell
/// what is unused. The contents do not change.
pub fn release_trailing_zeros(file: &File) -> io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let size = file.metadata()?.len();
        let mut buffer = vec![0; RESERVATION_CHUNK];
        let mut end = size;
        while end > 0 {
            let start = end.saturating_sub(RESERVATION_CHUNK as u64);
            let chunk = &mut buffer[..(end - start) as usize];
            file.read_exact_at(chunk, start)?;
            if let Some(last) = chunk.iter().rposition(|byte| *byte != 0) {
                end = start + last as u64 + 1;
                break;
            }
            end = start;
        }
        release_file_space(file, end.next_multiple_of(4096), size);
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let _ = file;
    Ok(())
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    const MIB: u64 = 1024 * 1024;

    fn allocated(file: &File) -> u64 {
        file.metadata().unwrap().blocks() * 512
    }

    fn file_with(data: &[(u64, &[u8])], size: u64) -> File {
        let file = tempfile::tempfile().unwrap();
        for (offset, bytes) in data {
            file.write_all_at(bytes, *offset).unwrap();
        }
        file.set_len(size).unwrap();
        file
    }

    fn assert_data(file: &File, data: &[(u64, &[u8])], size: u64) {
        assert_eq!(file.metadata().unwrap().len(), size);
        let mut content = vec![0u8; size as usize];
        file.read_exact_at(&mut content, 0).unwrap();
        for (offset, bytes) in data {
            let range = *offset as usize..*offset as usize + bytes.len();
            assert_eq!(&content[range.clone()], *bytes);
            content[range].fill(0);
        }
        assert!(content.iter().all(|byte| *byte == 0));
    }

    #[test]
    fn reservation_covers_existing_holes_and_growth_and_keeps_data() {
        let data: &[(u64, &[u8])] = &[(0, b"head"), (MIB, b"middle")];
        let file = file_with(data, 3 * MIB);
        reserve_file_space(&file, 0, 5 * MIB).unwrap();
        assert!(allocated(&file) >= 5 * MIB, "{}", allocated(&file));
        assert_data(&file, data, 5 * MIB);
    }

    #[test]
    fn existing_range_fallback_requires_complete_io() {
        let data = vec![0x5a; RESERVATION_CHUNK + 23];
        let size = data.len() as u64;
        let temp = tempfile::NamedTempFile::new().unwrap();
        let file = temp.as_file();
        file.write_all_at(&data, 0).unwrap();
        let read_only = File::open(temp.path()).unwrap();
        assert!(back_existing_range(&read_only, 3, size - 2).is_err());
        assert!(back_existing_range(file, 3, size + 1).is_err());
        back_existing_range(file, 3, size - 2).unwrap();
        assert_data(file, &[(0, &data)], size);
    }

    #[test]
    fn fallback_backs_sparse_file_and_growth() {
        let data: &[(u64, &[u8])] = &[(0, b"head"), (MIB, b"middle")];
        let file = file_with(data, 3 * MIB);
        back_existing_range(&file, 0, 3 * MIB).unwrap();
        write_zeros(&file, 3 * MIB, 5 * MIB).unwrap();
        assert!(allocated(&file) >= 5 * MIB, "{}", allocated(&file));
        assert_data(&file, data, 5 * MIB);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn release_keeps_the_size_and_the_data_before_it() {
        let data: &[(u64, &[u8])] = &[(0, b"head")];
        let file = file_with(data, 4);
        reserve_file_space(&file, 0, 4 * MIB).unwrap();
        release_file_space(&file, MIB, 4 * MIB);
        assert!(allocated(&file) < 2 * MIB, "{}", allocated(&file));
        assert_data(&file, data, 4 * MIB);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_the_zeros_at_the_end_are_released() {
        let last = MIB + 4096 * 3 + 17;
        let data: &[(u64, &[u8])] = &[(0, b"head"), (last, b"x")];
        let file = file_with(data, last + 1);
        reserve_file_space(&file, 0, 4 * MIB).unwrap();
        release_trailing_zeros(&file).unwrap();
        assert!(allocated(&file) < 2 * MIB, "{}", allocated(&file));
        assert_data(&file, data, 4 * MIB);

        let empty = file_with(&[], 2 * MIB);
        release_trailing_zeros(&empty).unwrap();
        assert_data(&empty, &[], 2 * MIB);
    }
}
