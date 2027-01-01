// SPDX-License-Identifier: GPL-3.0-or-later
//! The health of NVMe drives, from the SMART log that an ordinary user may read. IOKit gives it through a plug-in,
//! `NVMeSMARTLib`, with tables of functions as COM has them: `IOKit/storage/nvme/NVMeSMARTLibExternal.h` of the SDK.
//!
//! Each call opens the drive and closes it again. It asks the drive itself, which may take long.

use std::ffi::c_void;
use std::io;
use std::ptr::{self, NonNull};

use objc2_core_foundation::CFUUID;
use objc2_io_kit as sys;

use super::iokit::{self, Entry};

/// The log page "SMART / Health Information" has this size.
const LOG_SIZE: usize = 512;
/// The data that identifies a controller.
const IDENTIFY_SIZE: usize = 4096;
/// Where the model is in it.
const MODEL: std::ops::Range<usize> = 24..64;

/// What the SMART log of a drive says. NVM Express has the counters in 128 bits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Smart {
    /// One bit for each warning.
    pub critical_warning: u8,
    /// 0 when the drive tells none.
    pub temperature_kelvin: u16,
    /// Percent.
    pub available_spare: u8,
    /// Percent of the life that the maker expects; above 100 for a drive that is past it.
    pub percentage_used: u8,
    /// Thousands of blocks of 512 bytes.
    pub data_units_read: u128,
    pub data_units_written: u128,
    pub power_cycles: u128,
    pub power_on_hours: u128,
    pub unsafe_shutdowns: u128,
    pub media_errors: u128,
    pub error_log_entries: u128,
}

impl Smart {
    /// From the log page as the drive gives it, in little endian.
    fn parse(log: &[u8; LOG_SIZE]) -> Self {
        let wide = |at: usize| {
            let mut bytes = [0; 16];
            for (to, from) in bytes.iter_mut().zip(log.iter().skip(at)) {
                *to = *from;
            }
            u128::from_le_bytes(bytes)
        };
        Self {
            critical_warning: log[0],
            temperature_kelvin: u16::from_le_bytes([log[1], log[2]]),
            available_spare: log[3],
            percentage_used: log[5],
            data_units_read: wide(32),
            data_units_written: wide(48),
            power_cycles: wide(112),
            power_on_hours: wide(128),
            unsafe_shutdowns: wide(144),
            media_errors: wide(160),
            error_log_entries: wide(176),
        }
    }
}

/// The name of a model in its field: without the spaces and zeros around it, `_` for what cannot be printed.
fn model_in(field: &[u8]) -> String {
    let around = |byte: &u8| *byte == 0 || byte.is_ascii_whitespace() || *byte == 0x0b;
    let start = field.iter().position(|byte| !around(byte));
    let end = field.iter().rposition(|byte| !around(byte));
    let (Some(start), Some(end)) = (start, end) else {
        return String::new();
    };
    let printable = |byte: &u8| match byte {
        b' '..=b'~' => char::from(*byte),
        _ => '_',
    };
    let name = field.iter().take(end + 1).skip(start);
    name.map(printable).collect()
}

fn is_capable(entry: &Entry) -> bool {
    use super::cf::Value;

    match entry.property("NVMe SMART Capable") {
        Some(Value::Boolean(value)) => value,
        Some(Value::Integer(value)) => value != 0,
        Some(Value::Text(value)) => {
            value.eq_ignore_ascii_case("yes") || value.eq_ignore_ascii_case("true") || value == "1"
        }
        _ => false,
    }
}

/// The entries of the registry that say they give a SMART log. It looks at all entries, so not at each sample.
pub fn drives() -> io::Result<Vec<Entry>> {
    let mut all = iokit::services(c"IOService")?;
    all.retain(is_capable);
    Ok(all)
}

/// The plug-in of one drive, destroyed when it is dropped.
struct Plugin(NonNull<*mut sys::IOCFPlugInInterface>);

impl Drop for Plugin {
    fn drop(&mut self) {
        // SAFETY: the plug-in is ours and is destroyed only here
        unsafe { sys::IODestroyPlugInInterface(self.0.as_ptr()) };
    }
}

/// The functions of `IONVMeSMARTInterface`, as far as they are used.
#[repr(C)]
struct Functions {
    _reserved: *mut c_void,
    query_interface: *const c_void,
    add_reference: *const c_void,
    release: unsafe extern "C" fn(*mut c_void) -> u32,
    version: u16,
    revision: u16,
    smart_read_data: unsafe extern "C" fn(*mut c_void, *mut u8) -> sys::IOReturn,
    get_identify_data: unsafe extern "C" fn(*mut c_void, *mut u8, u32) -> sys::IOReturn,
}

/// The interface for SMART of one drive, released when it is dropped.
struct Interface(NonNull<*const Functions>);

impl Drop for Interface {
    fn drop(&mut self) {
        // SAFETY: the reference is ours and is given up only here
        unsafe { (self.functions().release)(self.this()) };
    }
}

impl Interface {
    fn this(&self) -> *mut c_void {
        self.0.as_ptr().cast()
    }

    fn functions(&self) -> &Functions {
        // SAFETY: an interface points to its table of functions, which lives as long as it does
        unsafe { &**self.0.as_ptr() }
    }
}

/// An open drive.
struct Session {
    // released before the plug-in is destroyed: fields are dropped in this order
    interface: Interface,
    _plugin: Plugin,
}

fn uuid(bytes: [u8; 16]) -> io::Result<objc2_core_foundation::CFRetained<CFUUID>> {
    let [a, b, c, d, e, f, g, h, i, j, k, l, m, n, o, p] = bytes;
    CFUUID::constant_uuid_with_bytes(None, a, b, c, d, e, f, g, h, i, j, k, l, m, n, o, p)
        .ok_or_else(|| io::ErrorKind::OutOfMemory.into())
}

fn failed(call: &str, result: i32) -> io::Error {
    io::Error::other(format!("{call} gives the error {result:#x}"))
}

impl Session {
    fn open(entry: &Entry) -> io::Result<Self> {
        let client = uuid([
            0xAA, 0x0F, 0xA6, 0xF9, 0xC2, 0xD6, 0x45, 0x7F, //
            0xB1, 0x0B, 0x59, 0xA1, 0x32, 0x53, 0x29, 0x2F,
        ])?;
        let plugin_interface = uuid([
            0xC2, 0x44, 0xE8, 0x58, 0x10, 0x9C, 0x11, 0xD4, //
            0x91, 0xD4, 0x00, 0x50, 0xE4, 0xC6, 0x42, 0x6F,
        ])?;
        let smart_interface = uuid([
            0xCC, 0xD1, 0xDB, 0x19, 0xFD, 0x9A, 0x4D, 0xAF, //
            0xBF, 0x95, 0x12, 0x45, 0x4B, 0x23, 0x0A, 0xB6,
        ])?;

        let mut plugin = ptr::null_mut();
        let mut score = 0;
        // SAFETY: the handle is one of an entry, and there are places for the answers
        let result = unsafe {
            sys::IOCreatePlugInInterfaceForService(
                entry.object(),
                Some(&client),
                Some(&plugin_interface),
                &raw mut plugin,
                &raw mut score,
            )
        };
        // taken over at once, so that it is destroyed on every way out
        let plugin = NonNull::new(plugin).map(Plugin);
        let plugin = match (result, plugin) {
            (sys::kIOReturnSuccess, Some(plugin)) => plugin,
            (error, _) => return Err(failed("IOCreatePlugInInterfaceForService", error)),
        };

        // SAFETY: a plug-in points to its table of functions
        let query = unsafe { (**plugin.0.as_ptr()).QueryInterface };
        let query = query.ok_or(io::ErrorKind::Unsupported)?;
        let mut interface: *mut c_void = ptr::null_mut();
        // SAFETY: the plug-in is alive, and there is a place for the interface
        let result = unsafe {
            query(
                plugin.0.as_ptr().cast(),
                smart_interface.uuid_bytes(),
                &raw mut interface,
            )
        };
        let interface = NonNull::new(interface.cast::<*const Functions>()).map(Interface);
        match (result, interface) {
            (0, Some(interface)) => Ok(Self {
                interface,
                _plugin: plugin,
            }),
            (error, _) => Err(failed("QueryInterface", error)),
        }
    }
}

/// The SMART log of a drive.
pub fn read(drive: &Entry) -> io::Result<Smart> {
    let session = Session::open(drive)?;
    let mut log = [0; LOG_SIZE];
    let interface = &session.interface;
    // SAFETY: the interface is open, and the buffer has the size of the log page
    let result =
        unsafe { (interface.functions().smart_read_data)(interface.this(), log.as_mut_ptr()) };
    match result {
        sys::kIOReturnSuccess => Ok(Smart::parse(&log)),
        error => Err(failed("SMARTReadData", error)),
    }
}

/// The model of a drive, as its controller names it. It may be empty.
pub fn model(drive: &Entry) -> io::Result<String> {
    let session = Session::open(drive)?;
    let mut data = [0; IDENTIFY_SIZE];
    let interface = &session.interface;
    // SAFETY: the buffer has the size of the data of a controller, which namespace 0 asks for
    let result = unsafe {
        (interface.functions().get_identify_data)(interface.this(), data.as_mut_ptr(), 0)
    };
    match result {
        sys::kIOReturnSuccess => Ok(model_in(data.get(MODEL).unwrap_or_default())),
        error => Err(failed("GetIdentifyData", error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_page_is_read_at_its_places() {
        let mut log = [0; LOG_SIZE];
        log[..6].copy_from_slice(&[0b10_0001, 0x33, 0x01, 99, 10, 2]);
        for (number, at) in [32, 48, 112, 128, 144, 160, 176].into_iter().enumerate() {
            log[at] = number as u8 + 1;
        }
        log[32 + 15] = 1;
        let smart = Smart::parse(&log);
        assert_eq!(
            smart,
            Smart {
                critical_warning: 0x21,
                temperature_kelvin: 307,
                available_spare: 99,
                percentage_used: 2,
                data_units_read: 1 + (1 << 120),
                data_units_written: 2,
                power_cycles: 3,
                power_on_hours: 4,
                unsafe_shutdowns: 5,
                media_errors: 6,
                error_log_entries: 7,
            }
        );
        assert_eq!(model_in(b"  A Model\t1\x01 \0\0 "), "A Model_1_");
        assert_eq!(model_in(b" \0 "), "");
    }

    #[test]
    fn an_entry_without_the_plug_in_is_an_error() {
        let platform = &iokit::services(c"IOPlatformExpertDevice").unwrap()[0];
        assert!(!is_capable(platform));
        assert!(read(platform).is_err() && model(platform).is_err());
    }

    /// Only one program at a time can ask a drive, and a daemon on this Mac does so too. Any other error is one.
    fn when_free<T>(ask: impl Fn() -> io::Result<T>) -> T {
        let busy = format!("{:#x}", sys::kIOReturnNoResources);
        let begun = std::time::Instant::now();
        loop {
            match ask() {
                Err(error) if error.to_string().ends_with(&busy) => {
                    assert!(begun.elapsed().as_secs() < 60, "{error}");
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                answer => return answer.unwrap(),
            }
        }
    }

    /// On a virtual machine there is none, and then there is nothing to show.
    #[test]
    fn the_drives_of_this_mac_answer_and_nothing_is_left() {
        crate::macos::alone(
            "macos::nvme::tests::the_drives_of_this_mac_answer_and_nothing_is_left",
            || {
                let found = drives().unwrap();
                let Some(drive) = found.first() else { return };
                assert!(!when_free(|| model(drive)).is_empty());
                let smart = when_free(|| read(drive));
                assert!((250..400).contains(&smart.temperature_kelvin), "{smart:?}");
                let used = || crate::anonymous_memory().unwrap();
                let round = || {
                    when_free(|| read(drive));
                };
                (0..20).for_each(|_| round());
                let before = used();
                (0..300).for_each(|_| round());
                let more = used().saturating_sub(before);
                assert!(more < 1 << 20, "{more} bytes more");
            },
        );
    }
}
