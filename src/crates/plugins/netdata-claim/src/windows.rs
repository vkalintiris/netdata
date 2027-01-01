// SPDX-License-Identifier: GPL-3.0-or-later
//! What only Windows has. `unsafe` is here because std has no message box.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr;

use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_OK, MessageBoxW};

pub fn message_box(title: &str, text: &str) {
    let wide = |text: &str| -> Vec<u16> { OsStr::new(text).encode_wide().chain([0]).collect() };
    let (title, text) = (wide(title), wide(text));
    // SAFETY: both strings end with a NUL and live over the call
    unsafe {
        MessageBoxW(
            ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONINFORMATION,
        );
    }
}
