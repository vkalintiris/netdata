// SPDX-License-Identifier: GPL-3.0-or-later
//! The printers, as the print spooler knows them.
//!
//! Every call here can hang: a printer may be a connection to a server that does not answer.

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::OsStringExt;
use std::{io, ptr};

use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PRINTER_NAME};
use windows_sys::Win32::Graphics::Printing::{
    ClosePrinter, EnumJobsW, EnumPrintersW, GetPrinterW, JOB_INFO_1W, OpenPrinterW,
    PRINTER_ENUM_CONNECTIONS, PRINTER_ENUM_LOCAL, PRINTER_HANDLE, PRINTER_INFO_2W, PRINTER_INFO_4W,
};

use super::text::wide;

/// A job that waits or prints.
#[derive(Clone, Copy, Debug)]
pub struct PrintJob {
    /// `JOB_STATUS_*`.
    pub status: u32,
    /// The driver or the port describes the state in its own words.
    pub has_status_text: bool,
}

/// The names of the printers of this machine and of the connections of the account. It asks no server.
pub fn printers() -> io::Result<Vec<OsString>> {
    let (buffer, count) = fill(|bytes, size, needed, count| {
        // SAFETY: the buffer has `size` bytes, and the other addresses are of values that live here
        unsafe {
            EnumPrintersW(
                PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS,
                ptr::null(),
                4,
                bytes,
                size,
                needed,
                count,
            )
        }
    })?;
    // SAFETY: the call wrote `count` entries at the start of the buffer, which is aligned for them
    let entries: &[PRINTER_INFO_4W] = unsafe { entries(&buffer, count) };
    // SAFETY: the names are in the buffer and end in zero
    Ok(entries
        .iter()
        .map(|e| unsafe { os_text(e.pPrinterName) })
        .collect())
}

/// A printer that is open.
pub struct Printer(PRINTER_HANDLE);

impl Printer {
    /// None when there is no printer of this name (any more).
    pub fn open(name: &OsStr) -> io::Result<Option<Self>> {
        let name = wide(name)?;
        let mut handle = PRINTER_HANDLE {
            Value: ptr::null_mut(),
        };
        // SAFETY: the name ends in zero, there is room for the handle, and null asks for the usual rights
        if unsafe { OpenPrinterW(name.as_ptr(), &raw mut handle, ptr::null()) } != 0 {
            return Ok(Some(Self(handle)));
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_INVALID_PRINTER_NAME.cast_signed()) {
            Ok(None)
        } else {
            Err(error)
        }
    }

    /// The flags `PRINTER_STATUS_*` and the number of jobs.
    pub fn state(&self) -> io::Result<(u32, u32)> {
        let (buffer, count) = fill(|bytes, size, needed, count| {
            // SAFETY: the printer is open, and the buffer has `size` bytes
            let done = unsafe { GetPrinterW(self.0, 2, bytes, size, needed) };
            // SAFETY: the address is of a value that lives here
            unsafe { *count = u32::from(done != 0) };
            done
        })?;
        // SAFETY: the call wrote one entry at the start of the buffer, which is aligned for it
        let info: &[PRINTER_INFO_2W] = unsafe { entries(&buffer, count) };
        let info = info.first().ok_or(io::ErrorKind::UnexpectedEof)?;
        Ok((info.Status, info.cJobs))
    }

    /// The jobs, the next one to print first.
    pub fn jobs(&self) -> io::Result<Vec<PrintJob>> {
        let (buffer, count) = fill(|bytes, size, needed, count| {
            // SAFETY: the printer is open, and the buffer has `size` bytes
            unsafe { EnumJobsW(self.0, 0, u32::MAX, 1, bytes, size, needed, count) }
        })?;
        // SAFETY: the call wrote `count` entries at the start of the buffer, which is aligned for them
        let jobs: &[JOB_INFO_1W] = unsafe { entries(&buffer, count) };
        let job = |job: &JOB_INFO_1W| PrintJob {
            status: job.Status,
            // SAFETY: the text, if there is one, is in the buffer and ends in zero
            has_status_text: !job.pStatus.is_null() && unsafe { *job.pStatus } != 0,
        };
        Ok(jobs.iter().map(job).collect())
    }
}

impl Drop for Printer {
    fn drop(&mut self) {
        // SAFETY: the handle is open, and only this has it
        unsafe { ClosePrinter(self.0) };
    }
}

/// Calls `call` with a buffer of the size that it asks for. It gives the buffer and the number of entries.
fn fill(
    mut call: impl FnMut(*mut u8, u32, *mut u32, *mut u32) -> i32,
) -> io::Result<(Vec<u64>, u32)> {
    // the entries hold pointers
    let mut buffer: Vec<u64> = Vec::new();
    // printers and jobs can appear between two calls
    for _ in 0..5 {
        let size = u32::try_from(size_of_val(buffer.as_slice())).unwrap_or(u32::MAX);
        let (mut needed, mut count) = (0, 0);
        let bytes = buffer.as_mut_ptr().cast();
        if call(bytes, size, &raw mut needed, &raw mut count) != 0 {
            return Ok((buffer, count));
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER.cast_signed()) || needed <= size {
            return Err(error);
        }
        buffer.resize((needed as usize).div_ceil(size_of::<u64>()), 0);
    }
    Err(io::Error::other("the printers or their jobs keep changing"))
}

/// # Safety
///
/// A call wrote `count` values of `T` at the start of the buffer.
unsafe fn entries<T>(buffer: &[u64], count: u32) -> &[T] {
    if count == 0 {
        return &[];
    }
    let count = (count as usize).min(size_of_val(buffer) / size_of::<T>());
    // SAFETY: the caller vouches for the values, and they are no longer than the buffer
    unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast(), count) }
}

/// # Safety
///
/// The address is null or that of a text that ends in zero.
unsafe fn os_text(text: *const u16) -> OsString {
    if text.is_null() {
        return OsString::new();
    }
    let mut length = 0;
    // SAFETY: the caller vouches for a zero, and nothing behind it is read
    let units = unsafe {
        while *text.add(length) != 0 {
            length += 1;
        }
        std::slice::from_raw_parts(text, length)
    };
    OsString::from_wide(units)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A machine without a printer and one with a stopped spooler pass too.
    #[test]
    fn the_printers_answer() {
        let Ok(names) = printers() else {
            return;
        };
        for name in names {
            let printer = Printer::open(&name).unwrap().unwrap();
            let (_, jobs) = printer.state().unwrap();
            let listed = printer.jobs().unwrap();
            assert!(jobs > 0 || listed.is_empty(), "{listed:?}");
        }
        assert!(
            Printer::open(OsStr::new("no printer of this name"))
                .unwrap()
                .is_none()
        );
    }
}
