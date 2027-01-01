// SPDX-License-Identifier: GPL-3.0-or-later
//! The calls of Windows: the publisher of events, and the standard handles.

#![allow(unsafe_code)]

use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle as _;
use std::ptr;

use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Console::{STD_ERROR_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle};
use windows_sys::Win32::System::Diagnostics::Etw::{
    EVENT_DATA_DESCRIPTOR, EVENT_DESCRIPTOR, EventProviderEnabled, EventRegister, EventUnregister,
    EventWrite, REGHANDLE,
};
use windows_sys::core::GUID;

use crate::events::{Event, FIELD_COUNT, PUBLISHER};

fn check(result: u32) -> io::Result<()> {
    match result {
        ERROR_SUCCESS => Ok(()),
        error => Err(io::Error::from_raw_os_error(error.cast_signed())),
    }
}

/// This process as the publisher `Netdata` of events.
pub(super) struct Publisher(REGHANDLE);

impl Publisher {
    /// It succeeds also when nothing on this machine takes the events: see [`Publisher::is_heard`].
    pub(super) fn new() -> io::Result<Self> {
        let id = GUID::from_u128(PUBLISHER);
        let mut handle = 0;
        // SAFETY: both addresses are valid for the call, and there is no callback
        check(unsafe { EventRegister(&raw const id, None, ptr::null(), &raw mut handle) })?;
        Ok(Self(handle))
    }

    /// Whether any channel takes the events: the publisher is registered, and not all its channels are off.
    pub(super) fn is_heard(&self) -> bool {
        // SAFETY: the handle is registered as long as `self` lives
        unsafe { EventProviderEnabled(self.0, 0, 0) }
    }

    pub(super) fn write(&self, event: &Event) -> io::Result<()> {
        // otherwise Windows says that all is well, and drops it
        if !self.is_heard() {
            return Err(io::Error::other("no channel of Netdata takes events"));
        }
        let descriptor = EVENT_DESCRIPTOR {
            Id: event.id,
            Version: 0,
            Channel: event.channel,
            Level: event.level,
            Opcode: 0,
            Task: 0,
            Keyword: event.keyword,
        };
        let mut data = [EVENT_DATA_DESCRIPTOR::default(); FIELD_COUNT];
        for (place, field) in data.iter_mut().zip(event.fields()) {
            place.Ptr = field.as_ptr() as u64;
            place.Size = size_of_val(field) as u32;
        }
        // SAFETY: the handle is registered, and each of the descriptors has the address and size of a field of `event`,
        // which outlives the call
        check(unsafe {
            EventWrite(
                self.0,
                &raw const descriptor,
                FIELD_COUNT as u32,
                data.as_ptr(),
            )
        })
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        // SAFETY: the handle was registered, and nobody uses it after this
        unsafe { EventUnregister(self.0) };
    }
}

fn set_standard(which: u32, file: &File) -> io::Result<()> {
    // SAFETY: the handle is open; that it stays open as long as it is the standard one is the promise of the callers below
    match unsafe { SetStdHandle(which, file.as_raw_handle()) } {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// Makes `file` the stderr of the process. The caller keeps it open until another one is in its place, and for a while
/// longer: a thread may be writing to it.
pub(super) fn set_stderr(file: &File) -> io::Result<()> {
    set_standard(STD_ERROR_HANDLE, file)
}

/// As [`set_stderr`].
pub(super) fn set_stdout(file: &File) -> io::Result<()> {
    set_standard(STD_OUTPUT_HANDLE, file)
}
