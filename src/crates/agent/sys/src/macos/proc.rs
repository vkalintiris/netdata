// SPDX-License-Identifier: GPL-3.0-or-later
//! `proc_pidinfo()`: what the kernel tells about a process. Of this process everything, of others to root only.

use std::ffi::c_int;
use std::{io, ptr};

use super::sysctl::{KernelStructure, kernel_structures};

kernel_structures!(libc::proc_taskinfo, libc::proc_bsdinfo, libc::proc_fdinfo);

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
    match unsafe { libc::proc_pidinfo(pid, flavour, argument, place, size) } {
        filled @ 1.. => Ok(filled.unsigned_abs() as usize),
        _ => Err(io::Error::last_os_error()),
    }
}

/// An answer that is one structure. Another size is an error: then the kernel has another one. Async-signal-safe.
pub fn info<T: KernelStructure>(pid: c_int, flavour: c_int, argument: u64) -> io::Result<T> {
    let mut answer = std::mem::MaybeUninit::<T>::zeroed();
    // SAFETY: as many bytes as `T` has, all of them zero
    let bytes =
        unsafe { std::slice::from_raw_parts_mut(answer.as_mut_ptr().cast::<u8>(), size_of::<T>()) };
    if ask(pid, flavour, argument, bytes)? != size_of::<T>() {
        return Err(io::ErrorKind::Unsupported.into());
    }
    // SAFETY: any bytes are a valid `T`
    Ok(unsafe { answer.assume_init() })
}

/// An answer that is a list.
pub fn list<T: KernelStructure>(pid: c_int, flavour: c_int, argument: u64) -> io::Result<Vec<T>> {
    let mut size = ask(pid, flavour, argument, &mut [])?;
    for _ in 0..TRIES {
        size += 16 * size_of::<T>();
        let mut buffer = vec![0; size];
        let filled = ask(pid, flavour, argument, &mut buffer)?;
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
}
