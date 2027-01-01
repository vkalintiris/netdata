// SPDX-License-Identifier: GPL-3.0-or-later
//! `sysctl()` of FreeBSD and macOS: the values of the kernel, by name or by number.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::{io, ptr};

/// How often a value that grows meanwhile is asked for again.
const TRIES: usize = 8;

/// Asks for the size of a value, then for the value. `call` gets the place for the value, or null, and its size.
fn read(call: impl Fn(*mut c_void, *mut usize) -> c_int) -> io::Result<Vec<u8>> {
    let mut error = io::Error::from_raw_os_error(libc::ENOMEM);
    for _ in 0..TRIES {
        let mut size = 0;
        if call(ptr::null_mut(), &mut size) != 0 {
            return Err(io::Error::last_os_error());
        }
        // lists such as that of threads can grow in between
        size += size / 8;
        let mut value = vec![0u8; size];
        if call(value.as_mut_ptr().cast(), &mut size) == 0 {
            value.truncate(size);
            return Ok(value);
        }
        error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::ENOMEM) {
            break;
        }
    }
    Err(error)
}

/// The bytes of a value.
pub fn bytes(name: &CStr) -> io::Result<Vec<u8>> {
    read(|value, size| {
        // SAFETY: the name ends in zero. `value` is null, or has room for `size` bytes. Nothing is set.
        unsafe { libc::sysctlbyname(name.as_ptr(), value, size, ptr::null_mut(), 0) }
    })
}

/// The bytes of a value that has no name, only numbers.
pub fn bytes_of(numbers: &[c_int]) -> io::Result<Vec<u8>> {
    let count = libc::c_uint::try_from(numbers.len()).map_err(io::Error::other)?;
    read(|value, size| {
        // macOS wants a pointer through which it could write, and does not
        let numbers = numbers.as_ptr().cast_mut();
        // SAFETY: there are `count` numbers. `value` is null, or has room for `size` bytes. Nothing is set.
        unsafe { libc::sysctl(numbers, count, value, size, ptr::null_mut(), 0) }
    })
}

/// A number without a sign, of 32 or 64 bits: both occur, and releases differ.
pub fn number(name: &CStr) -> Option<u64> {
    let bytes = bytes(name).ok()?;
    match bytes.len() {
        4 => Some(u32::from_ne_bytes(bytes.try_into().ok()?).into()),
        8 => Some(u64::from_ne_bytes(bytes.try_into().ok()?)),
        _ => None,
    }
}

/// A text, without the zero at its end and spaces around it.
pub fn text(name: &CStr) -> Option<String> {
    let bytes = bytes(name).ok()?;
    let text = bytes.split(|b| *b == 0).next()?;
    Some(String::from_utf8_lossy(text).trim().to_owned())
}

/// A structure that the kernel fills in.
///
/// # Safety
///
/// It is `#[repr(C)]`, and any bytes are a valid value of it: numbers, arrays of them, pointers that nobody follows.
pub unsafe trait KernelStructure: Sized {}

/// Says it of several structures, each with the same reason.
macro_rules! kernel_structures {
    ($($name:ty),+ $(,)?) => {
        $(
            // SAFETY: as in C, with numbers, arrays of numbers, and pointers that nobody follows
            unsafe impl $crate::unix::bsd::sysctl::KernelStructure for $name {}
        )+
    };
}
pub(crate) use kernel_structures;

/// The structures that a value consists of. A rest that is shorter than one is left out.
pub fn structures_in<T: KernelStructure>(value: &[u8]) -> impl Iterator<Item = T> {
    value.chunks_exact(size_of::<T>().max(1)).map(|one| {
        // SAFETY: there are as many bytes as `T` has, any of them are valid, and their alignment does not matter
        unsafe { ptr::read_unaligned(one.as_ptr().cast::<T>()) }
    })
}

/// A value that is one structure. Another size is an error: then the kernel has another structure, whose fields can be at
/// other places.
pub fn structure<T: KernelStructure>(name: &CStr) -> io::Result<T> {
    let value = bytes(name)?;
    let one = Some(&value).filter(|value| value.len() == size_of::<T>());
    let one = one.and_then(|value| structures_in(value).next());
    one.ok_or_else(|| other_size::<T>(name, value.len()))
}

/// The bytes of a value that is a table of structures. An error when it does not consist of whole ones.
pub fn table_of<T: KernelStructure>(name: &CStr) -> io::Result<Vec<u8>> {
    let value = bytes(name)?;
    if !value.len().is_multiple_of(size_of::<T>()) {
        return Err(other_size::<T>(name, value.len()));
    }
    Ok(value)
}

fn other_size<T>(name: &CStr, size: usize) -> io::Error {
    let known = size_of::<T>();
    io::Error::other(format!(
        "{name:?} has {size} bytes, and the structure that is known {known}"
    ))
}

/// A text in an array of the kernel, up to the zero at its end. The sign of `c_char` differs between architectures.
pub fn text_in(array: &[c_char]) -> Vec<u8> {
    let bytes = array.iter().map(|c| u8::from_ne_bytes(c.to_ne_bytes()));
    bytes.take_while(|byte| *byte != 0).collect()
}

/// A value that is an array of numbers of 64 bits, as `u_long` and `uint64_t`.
pub fn numbers(name: &CStr) -> io::Result<Vec<u64>> {
    Ok(structures_in(&bytes(name)?).collect())
}

kernel_structures!(u64, u32, i32, libc::timeval, libc::rlimit);
#[cfg(target_os = "freebsd")]
kernel_structures!(libc::kinfo_proc);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_have_types() {
        assert!(text(c"kern.ostype").is_some_and(|name| !name.is_empty()));
        assert!(number(c"hw.pagesize").is_some_and(|size| size >= 4096));
        assert!(number(c"hw.ncpu").is_some_and(|cpus| cpus > 0));
        assert_eq!(number(c"kern.osrelease"), None);
        assert!(bytes(c"no.such.value").is_err());
        assert!(structure::<libc::timeval>(c"kern.boottime").is_ok());
        assert!(structure::<libc::timeval>(c"hw.ncpu").is_err());
        // longer than what is known
        assert!(structure::<u32>(c"kern.boottime").is_err());
        assert_eq!(
            bytes_of(&[libc::CTL_KERN, libc::KERN_OSTYPE]).ok(),
            bytes(c"kern.ostype").ok()
        );
    }

    #[cfg(target_os = "freebsd")]
    #[test]
    fn tables_consist_of_whole_structures() {
        assert_eq!(numbers(c"kern.cp_time").map(|n| n.len()).ok(), Some(5));
        assert!(structure::<libc::kinfo_proc>(c"hw.pagesize").is_err());
        assert!(table_of::<libc::kinfo_proc>(c"kern.boottime").is_err());
        assert_eq!(
            table_of::<u64>(c"kern.cp_time").map(|t| t.len()).ok(),
            Some(40)
        );
    }
}
