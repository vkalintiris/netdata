// SPDX-License-Identifier: GPL-3.0-or-later
//! Texts and paths as the calls of Windows take and give them: UTF-16 that ends in zero.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, Prefix, absolute};

/// It fails for a text with a zero in it, which would be cut there.
pub fn wide(text: impl AsRef<OsStr>) -> io::Result<Vec<u16>> {
    let mut units: Vec<u16> = text.as_ref().encode_wide().collect();
    if units.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    units.push(0);
    Ok(units)
}

/// A path for a call that is not made by the standard library. A long one gets the prefix without which Windows takes only
/// 260 characters, and 248 for a directory.
pub(crate) fn wide_path(path: &Path) -> io::Result<Vec<u16>> {
    const LONGEST: usize = 247;
    let path = absolute(path)?;
    let units = wide(&path)?;
    if units.len() <= LONGEST {
        return Ok(units);
    }
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return Ok(units);
    };
    let (start, skipped) = match prefix.kind() {
        Prefix::Disk(_) => (r"\\?\", 0),
        // `\\server\share` has two of these already
        Prefix::UNC(..) => (r"\\?\UNC\", 2),
        _ => return Ok(units),
    };
    Ok(start
        .encode_utf16()
        .chain(units.into_iter().skip(skipped))
        .collect())
}

/// The characters at an address, up to their zero; empty when there are none.
///
/// # Safety
///
/// The address is null or that of a text that ends in zero, which stays as it is for `'a`.
pub unsafe fn units_at<'a>(text: *const u16) -> &'a [u16] {
    if text.is_null() {
        return &[];
    }
    let mut length = 0;
    // SAFETY: the caller vouches for a zero, and nothing behind it is read
    unsafe {
        while *text.add(length) != 0 {
            length += 1;
        }
        std::slice::from_raw_parts(text, length)
    }
}

/// The text at an address, up to its zero; empty when there is none.
///
/// # Safety
///
/// The address is null or that of a text that ends in zero.
pub(crate) unsafe fn from_pointer(text: *const u16) -> String {
    // SAFETY: the caller vouches for it, and the characters are copied at once
    String::from_utf16_lossy(unsafe { units_at(text) })
}

/// The text up to the first zero.
pub fn until_zero(units: &[u16]) -> String {
    let text = units.split(|unit| *unit == 0).next().unwrap_or_default();
    String::from_utf16_lossy(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_path_gets_its_prefix() {
        let text = |path: &str| until_zero(&wide_path(Path::new(path)).unwrap());
        let long = "x".repeat(300);
        assert_eq!(text(r"C:\a\..\b/c"), r"C:\b\c");
        assert_eq!(text(&format!(r"C:\{long}")), format!(r"\\?\C:\{long}"));
        assert_eq!(
            text(&format!(r"\\host\share\{long}")),
            format!(r"\\?\UNC\host\share\{long}")
        );
        assert_eq!(text(&format!(r"\\?\C:\{long}")), format!(r"\\?\C:\{long}"));
        assert!(wide("a\0b").is_err());
    }
}
