// SPDX-License-Identifier: GPL-3.0-or-later
//! `proc_pidinfo()` and its relatives: what the kernel tells about a process. Of processes of other users it takes root for
//! all but the path.

use std::ffi::c_int;
use std::{io, ptr};

use nix::errno::Errno;

use super::sysctl::{KernelStructure, kernel_structures};

kernel_structures!(
    libc::proc_taskinfo,
    libc::proc_bsdinfo,
    libc::proc_taskallinfo,
    libc::proc_fdinfo,
    libc::rusage_info_v4,
);

/// How often a list that grows meanwhile is asked for again.
const TRIES: usize = 8;

/// This process. It is a system call, so the number is right after a `fork` too.
pub fn this() -> c_int {
    nix::unistd::getpid().as_raw()
}

fn ask(pid: c_int, flavour: c_int, argument: u64, buffer: &mut [u8]) -> io::Result<usize> {
    let size = c_int::try_from(buffer.len()).map_err(io::Error::other)?;
    let place = match size {
        0 => ptr::null_mut(),
        _ => buffer.as_mut_ptr().cast(),
    };
    // SAFETY: `place` is null with the size 0, which asks for the size, or has room for `size` bytes
    filled(unsafe { libc::proc_pidinfo(pid, flavour, argument, place, size) })
}

/// An answer that is one structure. Another size is an error: then the kernel has another one. Async-signal-safe.
pub fn info<T: KernelStructure>(pid: c_int, flavour: c_int, argument: u64) -> io::Result<T> {
    one(|bytes| ask(pid, flavour, argument, bytes))
}

/// `call` fills the bytes of a structure, and returns how many it filled.
fn one<T: KernelStructure>(call: impl FnOnce(&mut [u8]) -> io::Result<usize>) -> io::Result<T> {
    let mut answer = std::mem::MaybeUninit::<T>::zeroed();
    // SAFETY: as many bytes as `T` has, all of them zero
    let bytes =
        unsafe { std::slice::from_raw_parts_mut(answer.as_mut_ptr().cast::<u8>(), size_of::<T>()) };
    if call(bytes)? != size_of::<T>() {
        return Err(io::ErrorKind::Unsupported.into());
    }
    // SAFETY: any bytes are a valid `T`
    Ok(unsafe { answer.assume_init() })
}

/// The same about a descriptor of a process.
pub fn file_info<T: KernelStructure>(pid: c_int, fd: c_int, flavour: c_int) -> io::Result<T> {
    one(|bytes| {
        let size = c_int::try_from(bytes.len()).map_err(io::Error::other)?;
        // SAFETY: there is room for `size` bytes
        filled(unsafe { libc::proc_pidfdinfo(pid, fd, flavour, bytes.as_mut_ptr().cast(), size) })
    })
}

/// What a process used.
pub fn usage(pid: c_int) -> io::Result<libc::rusage_info_v4> {
    one(|bytes| {
        let place = bytes.as_mut_ptr().cast();
        // SAFETY: there is room for the structure of this version, which the kernel always fills whole
        match unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, place) } {
            0 => Ok(bytes.len()),
            _ => Err(io::Error::last_os_error()),
        }
    })
}

/// Writes the path of the program of a process, and returns its length.
pub fn path(pid: c_int, buffer: &mut [u8]) -> io::Result<usize> {
    let size = u32::try_from(buffer.len()).map_err(io::Error::other)?;
    // SAFETY: there is room for `size` bytes
    filled(unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), size) })
}

/// Zero is an error of these calls. Only for a list it can also say that there is nothing, see [`list`].
fn filled(result: c_int) -> io::Result<usize> {
    match result {
        1.. => Ok(result.unsigned_abs() as usize),
        _ => Err(io::Error::last_os_error()),
    }
}

/// An answer that is a list.
pub fn list<T: KernelStructure>(pid: c_int, flavour: c_int, argument: u64) -> io::Result<Vec<T>> {
    // of a process that has none the kernel gives nothing and sets no error: an old one must not be taken for it
    let ask = |buffer: &mut [u8]| {
        Errno::clear();
        match ask(pid, flavour, argument, buffer) {
            Err(error) if error.raw_os_error() == Some(0) => Ok(0),
            answer => answer,
        }
    };
    let mut size = ask(&mut [])?;
    for _ in 0..TRIES {
        size += 16 * size_of::<T>();
        let mut buffer = vec![0; size];
        let filled = ask(&mut buffer)?;
        // a full buffer may have cut the list
        if filled < size {
            buffer.truncate(filled);
            return Ok(super::sysctl::structures_in(&buffer).collect());
        }
        size *= 2;
    }
    Err(io::Error::other("the list grows faster than it is read"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_is_told_of() {
        let info: libc::proc_bsdinfo = info(this(), libc::PROC_PIDTBSDINFO, 0).unwrap();
        assert_eq!(info.pbi_pid, std::process::id());
        // another structure than the flavour has
        assert!(super::info::<libc::proc_taskinfo>(this(), libc::PROC_PIDTBSDINFO, 0).is_err());
        assert!(super::info::<libc::proc_bsdinfo>(-1, libc::PROC_PIDTBSDINFO, 0).is_err());
    }

    #[test]
    fn a_process_without_open_files_has_an_empty_list() {
        let script = "use POSIX; POSIX::close($_) for 0..255; sleep 1000";
        let mut child = std::process::Command::new("/usr/bin/perl")
            .args(["-e", script])
            .spawn()
            .unwrap();
        let pid = child.id().cast_signed();
        let begin = std::time::Instant::now();
        let open = loop {
            Errno::EPERM.set();
            let open = list::<libc::proc_fdinfo>(pid, libc::PROC_PIDLISTFDS, 0);
            // it has some until the script runs
            let ready = !matches!(&open, Ok(open) if !open.is_empty());
            if ready || begin.elapsed().as_secs() > 60 {
                break open;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(open.unwrap().is_empty());
        assert!(list::<libc::proc_fdinfo>(-1, libc::PROC_PIDLISTFDS, 0).is_err());
    }
}
