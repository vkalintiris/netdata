// SPDX-License-Identifier: GPL-3.0-or-later
//! The devices of one class, as the disks or the batteries, and requests to their drivers.

use std::ffi::OsString;
use std::fs::File;
use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};
use std::{io, ptr};

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HDEVINFO, SP_DEVICE_INTERFACE_DATA,
    SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA, SPDRP_FRIENDLYNAME,
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW, SetupDiGetDeviceRegistryPropertyW,
};
use windows_sys::Win32::Foundation::{ERROR_NO_MORE_ITEMS, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::core::GUID;

use super::{check, text::until_zero};

/// The devices of a class that are plugged in.
pub(super) struct Devices {
    list: HDEVINFO,
    class: GUID,
}

impl Drop for Devices {
    fn drop(&mut self) {
        // SAFETY: the list is open, and nobody uses it after this
        unsafe { SetupDiDestroyDeviceInfoList(self.list) };
    }
}

/// A device of the list.
pub(super) struct Device {
    /// To open it.
    pub path: OsString,
    entry: SP_DEVINFO_DATA,
}

impl Devices {
    pub fn of_class(class: GUID) -> io::Result<Self> {
        // SAFETY: the class lives through the call, and null is no filter and no window
        let list = unsafe {
            SetupDiGetClassDevsW(
                &raw const class,
                ptr::null(),
                ptr::null_mut(),
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            )
        };
        if list == INVALID_HANDLE_VALUE as HDEVINFO {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { list, class })
    }

    /// The device at a place of the list. None behind the last one; the inner error is that of a device that is removed just
    /// now, and others may follow.
    pub fn get(&self, at: u32) -> io::Result<Option<io::Result<Device>>> {
        let mut interface = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        // SAFETY: the list is open, the class is there, and the structure says its size
        let found = check(unsafe {
            SetupDiEnumDeviceInterfaces(
                self.list,
                ptr::null(),
                &raw const self.class,
                at,
                &raw mut interface,
            )
        });
        match found {
            Ok(()) => Ok(Some(self.device(&interface))),
            Err(error) if error.raw_os_error() == Some(ERROR_NO_MORE_ITEMS.cast_signed()) => {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    fn device(&self, interface: &SP_DEVICE_INTERFACE_DATA) -> io::Result<Device> {
        let mut size = 0;
        // SAFETY: without a buffer it only says the size, and that as an error
        unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                self.list,
                interface,
                ptr::null_mut(),
                0,
                &raw mut size,
                ptr::null_mut(),
            )
        };
        if (size as usize) < size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() {
            return Err(io::Error::last_os_error());
        }
        // of numbers of 4 bytes, as the structure wants to be aligned
        let mut detail = vec![0_u32; (size as usize).div_ceil(size_of::<u32>())];
        if let Some(first) = detail.first_mut() {
            // of the fixed part alone, as Windows wants it
            *first = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
        }
        let mut entry = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        // SAFETY: the buffer has at least `size` bytes, is aligned, and begins with the size of the fixed part; the entry
        // says its size
        check(unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                self.list,
                interface,
                detail.as_mut_ptr().cast(),
                size,
                ptr::null_mut(),
                &raw mut entry,
            )
        })?;
        // the path follows the size
        let path: Vec<u16> = detail
            .iter()
            .skip(1)
            .flat_map(|two| [*two as u16, (*two >> 16) as u16])
            .take_while(|unit| *unit != 0)
            .collect();
        Ok(Device {
            path: OsString::from_wide(&path),
            entry,
        })
    }

    /// What people call it: `Red Hat VirtIO SCSI Disk Device`.
    pub fn name(&self, device: &Device) -> io::Result<String> {
        let mut name = [0_u16; 512];
        // SAFETY: the entry is one of the list, and the length is that of the buffer in bytes
        check(unsafe {
            SetupDiGetDeviceRegistryPropertyW(
                self.list,
                &raw const device.entry,
                SPDRP_FRIENDLYNAME,
                ptr::null_mut(),
                name.as_mut_ptr().cast(),
                size_of_val(&name) as u32,
                ptr::null_mut(),
            )
        })?;
        Ok(until_zero(&name))
    }
}

/// A request to the driver of a device, with one structure in and one out.
///
/// # Safety
///
/// The request `code` takes an `I` and writes an `O`, which are structures of numbers.
pub(super) unsafe fn control<I, O: Default>(device: &File, code: u32, input: &I) -> io::Result<O> {
    let mut output = O::default();
    let mut written = 0;
    // SAFETY: both structures live through the call and have the sizes that are given; the handle is open and not
    // overlapped, so the call ends before it returns
    check(unsafe {
        DeviceIoControl(
            device.as_raw_handle(),
            code,
            ptr::from_ref(input).cast(),
            size_of::<I>() as u32,
            (&raw mut output).cast(),
            size_of::<O>() as u32,
            &raw mut written,
            ptr::null_mut(),
        )
    })?;
    Ok(output)
}
