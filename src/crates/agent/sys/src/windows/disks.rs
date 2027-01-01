// SPDX-License-Identifier: GPL-3.0-or-later
//! The disks of the machine, without WMI, which can hang for minutes.

use std::fs::OpenOptions;
use std::mem::{size_of, zeroed};
use std::os::windows::{ffi::OsStringExt, fs::OpenOptionsExt, io::AsRawHandle};
use std::{ffi::OsString, io, ptr};

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HDEVINFO, SP_DEVICE_INTERFACE_DATA,
    SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA, SPDRP_FRIENDLYNAME,
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW, SetupDiGetDeviceRegistryPropertyW,
};
use windows_sys::Win32::Foundation::{ERROR_NO_MORE_ITEMS, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    GUID_DEVINTERFACE_DISK, IOCTL_STORAGE_GET_DEVICE_NUMBER, STORAGE_DEVICE_NUMBER,
};

use super::text::until_zero;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Disk {
    /// As in `\\.\PHYSICALDRIVE0`, and in the performance counters.
    pub number: u32,
    /// The name of the device, which WMI calls its model: `Red Hat VirtIO SCSI Disk Device`. Empty when it has none.
    pub model: String,
}

/// A disk that does not say its number is left out. It may hang while a disk does not answer.
pub fn disks() -> io::Result<Vec<Disk>> {
    let list = List::open()?;
    let mut disks = Vec::new();
    for index in 0.. {
        let Some(interface) = list.interface(index)? else {
            break;
        };
        // one that is removed just now
        let Ok((path, device)) = list.device(&interface) else {
            continue;
        };
        if let Ok(number) = number_of(&path) {
            let model = list.name(&device).unwrap_or_default();
            disks.push(Disk { number, model });
        }
    }
    Ok(disks)
}

/// The disks that are plugged in.
struct List(HDEVINFO);

impl Drop for List {
    fn drop(&mut self) {
        // SAFETY: the list is open, and nobody uses it after this
        unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}

fn check(result: i32) -> io::Result<()> {
    match result {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

impl List {
    fn open() -> io::Result<Self> {
        // SAFETY: the class is a static, and the others may be null
        let list = unsafe {
            SetupDiGetClassDevsW(
                &GUID_DEVINTERFACE_DISK,
                ptr::null(),
                ptr::null_mut(),
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            )
        };
        if list == INVALID_HANDLE_VALUE as HDEVINFO {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(list))
    }

    /// None behind the last one.
    fn interface(&self, index: u32) -> io::Result<Option<SP_DEVICE_INTERFACE_DATA>> {
        // SAFETY: a structure of numbers, for which zero is a value
        let mut interface: SP_DEVICE_INTERFACE_DATA = unsafe { zeroed() };
        interface.cbSize = size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
        // SAFETY: the list is open, the class is a static, and the structure says its size
        let found = check(unsafe {
            SetupDiEnumDeviceInterfaces(
                self.0,
                ptr::null(),
                &GUID_DEVINTERFACE_DISK,
                index,
                &raw mut interface,
            )
        });
        match found {
            Ok(()) => Ok(Some(interface)),
            Err(error) if error.raw_os_error() == Some(ERROR_NO_MORE_ITEMS.cast_signed()) => {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// The path to open it, and its entry in the list.
    fn device(
        &self,
        interface: &SP_DEVICE_INTERFACE_DATA,
    ) -> io::Result<(OsString, SP_DEVINFO_DATA)> {
        // SAFETY: a structure of numbers, for which zero is a value
        let mut device: SP_DEVINFO_DATA = unsafe { zeroed() };
        device.cbSize = size_of::<SP_DEVINFO_DATA>() as u32;
        let mut size = 0;
        // SAFETY: without a buffer it only says the size, and that as an error
        unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                self.0,
                interface,
                ptr::null_mut(),
                0,
                &raw mut size,
                ptr::null_mut(),
            )
        };
        const HEAD: usize = size_of::<u32>();
        if (size as usize) < size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() {
            return Err(io::Error::last_os_error());
        }
        // of numbers of 4 bytes, as the structure wants to be aligned
        let mut detail = vec![0_u32; (size as usize).div_ceil(HEAD)];
        if let Some(first) = detail.first_mut() {
            // of the fixed part alone, as Windows wants it
            *first = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
        }
        // SAFETY: the buffer has at least `size` bytes, is aligned, and begins with the size of the fixed part; the device
        // says its size
        check(unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                self.0,
                interface,
                detail.as_mut_ptr().cast(),
                size,
                ptr::null_mut(),
                &raw mut device,
            )
        })?;
        // the path follows the size
        let path: Vec<u16> = detail
            .iter()
            .skip(1)
            .flat_map(|two| [*two as u16, (*two >> 16) as u16])
            .take_while(|unit| *unit != 0)
            .collect();
        Ok((OsString::from_wide(&path), device))
    }

    fn name(&self, device: &SP_DEVINFO_DATA) -> io::Result<String> {
        let mut name = [0_u16; 512];
        // SAFETY: the device is one of the list, and the length is that of the buffer in bytes
        check(unsafe {
            SetupDiGetDeviceRegistryPropertyW(
                self.0,
                device,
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

fn number_of(path: &OsString) -> io::Result<u32> {
    // no right to its content is needed for this
    let disk = OpenOptions::new().access_mode(0).open(path)?;
    // SAFETY: a structure of numbers, for which zero is a value
    let mut number: STORAGE_DEVICE_NUMBER = unsafe { zeroed() };
    let mut written = 0;
    // SAFETY: the disk is open, the length is that of the structure, and nothing is overlapped
    check(unsafe {
        DeviceIoControl(
            disk.as_raw_handle(),
            IOCTL_STORAGE_GET_DEVICE_NUMBER,
            ptr::null(),
            0,
            (&raw mut number).cast(),
            size_of::<STORAGE_DEVICE_NUMBER>() as u32,
            &raw mut written,
            ptr::null_mut(),
        )
    })?;
    Ok(number.DeviceNumber)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_disk_has_a_number_and_a_model() {
        let disks = disks().unwrap();
        let first = disks.iter().find(|disk| disk.number == 0).unwrap();
        assert!(!first.model.is_empty());
    }
}
