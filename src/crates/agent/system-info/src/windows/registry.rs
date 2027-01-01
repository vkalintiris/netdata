// SPDX-License-Identifier: GPL-3.0-or-later
//! What [`nd_sys::windows::registry`] does not tell.

use std::ptr;

use nd_sys::windows::text::wide;
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, RegCloseKey, RegOpenKeyExW,
};

/// Whether `HKEY_LOCAL_MACHINE` has the key and lets it be read.
pub(crate) fn has_key(key: &str) -> bool {
    let Ok(name) = wide(key) else { return false };
    let mut opened: HKEY = ptr::null_mut();
    // SAFETY: the name ends in zero, and there is room for the handle
    let result = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            name.as_ptr(),
            0,
            KEY_READ | KEY_WOW64_64KEY,
            &raw mut opened,
        )
    };
    if result != ERROR_SUCCESS {
        return false;
    }
    // SAFETY: it was just opened, and nothing else has it
    unsafe { RegCloseKey(opened) };
    true
}
