// SPDX-License-Identifier: GPL-3.0-or-later
//! The batteries, as their drivers tell them.

use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::AsRawHandle;
use std::ptr;

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, GUID_DEVCLASS_BATTERY, HDEVINFO,
    SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W, SetupDiDestroyDeviceInfoList,
    SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
};
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Power::{
    BATTERY_INFORMATION, BATTERY_QUERY_INFORMATION, BATTERY_STATUS, BATTERY_WAIT_STATUS,
    BatteryInformation, IOCTL_BATTERY_QUERY_INFORMATION, IOCTL_BATTERY_QUERY_STATUS,
    IOCTL_BATTERY_QUERY_TAG,
};

/// What never happens in a machine; it ends a list that Windows does not end.
const MOST: u32 = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Battery {
    /// Its place in the list of Windows, from 1.
    pub number: u32,
    /// What it holds when full, in the unit of [`BatteryStatus::capacity`]; `u32::MAX` is unknown.
    pub full_charged_capacity: u32,
    /// None when the driver did not answer.
    pub status: Option<BatteryStatus>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatteryStatus {
    /// What is in it now; `u32::MAX` is unknown.
    pub capacity: u32,
    /// In millivolts; `u32::MAX` is unknown.
    pub voltage: u32,
}

/// The batteries that are there. One that cannot be opened, or that has no cell in it, is left out.
pub fn batteries() -> io::Result<Vec<Battery>> {
    let devices = Devices::of_batteries()?;
    let batteries = (0..MOST).map_while(|at| devices.path(at).map(|path| (at, path)));
    Ok(batteries
        .filter_map(|(at, path)| battery(at + 1, path.ok()?).ok())
        .collect())
}

/// The list of the devices of one class.
struct Devices(HDEVINFO);

impl Drop for Devices {
    fn drop(&mut self) {
        // SAFETY: the list is open, and only this has it
        unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}

impl Devices {
    fn of_batteries() -> io::Result<Self> {
        // SAFETY: the class is a static, and null is no filter and no window
        let list = unsafe {
            SetupDiGetClassDevsW(
                &GUID_DEVCLASS_BATTERY,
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

    /// The path of the device at a place of the list. None after the last one.
    fn path(&self, at: u32) -> Option<io::Result<OsString>> {
        let mut interface = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        // SAFETY: the list is open, and the structure says its size
        let found = unsafe {
            SetupDiEnumDeviceInterfaces(
                self.0,
                ptr::null(),
                &GUID_DEVCLASS_BATTERY,
                at,
                &raw mut interface,
            )
        };
        (found != 0).then(|| self.detail(&interface))
    }

    fn detail(&self, interface: &SP_DEVICE_INTERFACE_DATA) -> io::Result<OsString> {
        let mut needed = 0;
        // SAFETY: without a buffer the call only says how large it must be
        unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                self.0,
                interface,
                ptr::null_mut(),
                0,
                &raw mut needed,
                ptr::null_mut(),
            );
        }
        let header = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
        if (needed as usize) < header {
            return Err(io::Error::last_os_error());
        }
        // of 32 bits for the alignment of the structure
        let mut buffer = vec![0u32; (needed as usize).div_ceil(size_of::<u32>())];
        let detail = buffer
            .as_mut_ptr()
            .cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
        // SAFETY: the buffer is aligned and has at least `needed` bytes; the size is that of the header alone
        let result = unsafe {
            (*detail).cbSize = header as u32;
            SetupDiGetDeviceInterfaceDetailW(
                self.0,
                interface,
                detail,
                needed,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if result == 0 {
            return Err(io::Error::last_os_error());
        }
        // the path follows the size, up to its zero
        let units: Vec<u16> = buffer
            .iter()
            .flat_map(|unit| [*unit as u16, (*unit >> 16) as u16])
            .skip(size_of::<u32>() / size_of::<u16>())
            .take_while(|unit| *unit != 0)
            .collect();
        Ok(OsString::from_wide(&units))
    }
}

fn battery(number: u32, path: OsString) -> io::Result<Battery> {
    let device = File::options().read(true).write(true).open(path)?;
    // it does not wait for a cell to be put in
    let tag: u32 = control(&device, IOCTL_BATTERY_QUERY_TAG, &0u32)?;
    if tag == 0 {
        return Err(io::ErrorKind::NotFound.into());
    }
    let query = BATTERY_QUERY_INFORMATION {
        BatteryTag: tag,
        InformationLevel: BatteryInformation,
        AtRate: 0,
    };
    let information: BATTERY_INFORMATION =
        control(&device, IOCTL_BATTERY_QUERY_INFORMATION, &query)?;
    let wait = BATTERY_WAIT_STATUS {
        BatteryTag: tag,
        ..Default::default()
    };
    let status: io::Result<BATTERY_STATUS> = control(&device, IOCTL_BATTERY_QUERY_STATUS, &wait);
    Ok(Battery {
        number,
        full_charged_capacity: information.FullChargedCapacity,
        status: status.ok().map(|status| BatteryStatus {
            capacity: status.Capacity,
            voltage: status.Voltage,
        }),
    })
}

/// A request to a driver, with one structure in and one out. `O` must be a structure of numbers.
fn control<I, O: Default>(device: &File, code: u32, input: &I) -> io::Result<O> {
    let mut output = O::default();
    let mut written = 0;
    // SAFETY: both structures live through the call and have the sizes that are given; the handle is open and not
    // overlapped, so the call ends before it returns
    let result = unsafe {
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
    };
    if result == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_of_a_machine_with_or_without_batteries() {
        let batteries = batteries().unwrap();
        assert!(batteries.iter().all(|battery| battery.number > 0));
    }
}
