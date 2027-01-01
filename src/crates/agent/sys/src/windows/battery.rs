// SPDX-License-Identifier: GPL-3.0-or-later
//! The batteries, as their drivers tell them.

use std::ffi::OsStr;
use std::fs::File;
use std::io;

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::GUID_DEVCLASS_BATTERY;
use windows_sys::Win32::System::Power::{
    BATTERY_INFORMATION, BATTERY_QUERY_INFORMATION, BATTERY_STATUS, BATTERY_WAIT_STATUS,
    BatteryInformation, IOCTL_BATTERY_QUERY_INFORMATION, IOCTL_BATTERY_QUERY_STATUS,
    IOCTL_BATTERY_QUERY_TAG,
};

use super::devices::{Devices, control};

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
    let list = Devices::of_class(GUID_DEVCLASS_BATTERY)?;
    let mut batteries = Vec::new();
    for at in 0..MOST {
        let Some(device) = list.get(at)? else { break };
        batteries.extend(device.and_then(|device| battery(at + 1, &device.path)));
    }
    Ok(batteries)
}

fn battery(number: u32, path: &OsStr) -> io::Result<Battery> {
    let device = File::options().read(true).write(true).open(path)?;
    // it does not wait for a cell to be put in
    // SAFETY: the request takes the time to wait and gives a number
    let tag: u32 = unsafe { control(&device, IOCTL_BATTERY_QUERY_TAG, &0u32) }?;
    if tag == 0 {
        return Err(io::ErrorKind::NotFound.into());
    }
    let query = BATTERY_QUERY_INFORMATION {
        BatteryTag: tag,
        InformationLevel: BatteryInformation,
        AtRate: 0,
    };
    // SAFETY: with this level the request takes and gives these structures of numbers
    let information: BATTERY_INFORMATION =
        unsafe { control(&device, IOCTL_BATTERY_QUERY_INFORMATION, &query) }?;
    let wait = BATTERY_WAIT_STATUS {
        BatteryTag: tag,
        ..Default::default()
    };
    // SAFETY: the request takes and gives these structures of numbers
    let status: io::Result<BATTERY_STATUS> =
        unsafe { control(&device, IOCTL_BATTERY_QUERY_STATUS, &wait) };
    Ok(Battery {
        number,
        full_charged_capacity: information.FullChargedCapacity,
        status: status.ok().map(|status| BatteryStatus {
            capacity: status.Capacity,
            voltage: status.Voltage,
        }),
    })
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
