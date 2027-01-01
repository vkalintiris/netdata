// SPDX-License-Identifier: GPL-3.0-or-later
//! Values of `HKEY_LOCAL_MACHINE`, as programs of 64 bits see it.

use std::io;
use std::ptr;

use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, REG_ROUTINE_FLAGS, RRF_RT_DWORD, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY,
    RegGetValueW,
};

use super::text::{until_zero, wide};

/// Reads into `buffer` and returns how many bytes there are, which can be more than fit.
fn read(key: &str, value: &str, flags: REG_ROUTINE_FLAGS, buffer: &mut [u16]) -> io::Result<usize> {
    let (key, value) = (wide(key)?, wide(value)?);
    let mut size = u32::try_from(size_of_val(buffer)).unwrap_or(u32::MAX);
    // SAFETY: the names end in zero, and `size` is not above the size of the buffer
    let result = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            flags | RRF_SUBKEY_WOW6464KEY,
            ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &raw mut size,
        )
    };
    match result {
        ERROR_SUCCESS | ERROR_MORE_DATA => Ok(size as usize),
        error => Err(io::Error::from_raw_os_error(error.cast_signed())),
    }
}

/// A text. It fails with `NotFound` when there is no such value.
pub fn text(key: &str, value: &str) -> io::Result<String> {
    let mut buffer = vec![0; 128];
    loop {
        let units = read(key, value, RRF_RT_REG_SZ, &mut buffer)?.div_ceil(2);
        if let Some(text) = buffer.get(..units) {
            return Ok(until_zero(text));
        }
        buffer.resize(units, 0);
    }
}

/// A number of 32 bits. It fails with `NotFound` when there is no such value.
pub fn number(key: &str, value: &str) -> io::Result<u32> {
    let mut buffer = [0; 2];
    read(key, value, RRF_RT_DWORD, &mut buffer)?;
    let [low, high] = buffer.map(u32::from);
    Ok(high << 16 | low)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VERSION: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";

    #[test]
    fn values_are_read_by_their_kind() {
        assert!(
            text(VERSION, "CurrentBuildNumber")
                .unwrap()
                .parse::<u32>()
                .is_ok()
        );
        assert!(number(VERSION, "CurrentMajorVersionNumber").unwrap() >= 10);
        // more than the first buffer has
        let path = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";
        assert!(text(path, "PATHEXT").unwrap().starts_with(".COM;"));
        for (key, value) in [(VERSION, "no such value"), (r"SOFTWARE\no such key", "")] {
            assert_eq!(
                text(key, value).unwrap_err().kind(),
                io::ErrorKind::NotFound
            );
        }
        assert!(number(VERSION, "CurrentBuildNumber").is_err());
    }
}
