// SPDX-License-Identifier: GPL-3.0-or-later
//! The disks of the machine, without WMI, which can hang for minutes.

use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io;
use std::os::windows::fs::OpenOptionsExt;

use windows_sys::Win32::System::Ioctl::{
    GUID_DEVINTERFACE_DISK, IOCTL_STORAGE_GET_DEVICE_NUMBER, STORAGE_DEVICE_NUMBER,
};

use super::devices::{Devices, control};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Disk {
    /// As in `\\.\PHYSICALDRIVE0`, and in the performance counters.
    pub number: u32,
    /// The name of the device, which WMI calls its model: `Red Hat VirtIO SCSI Disk Device`. Empty when it has none.
    pub model: String,
}

/// A disk that does not say its number is left out. It may hang while a disk does not answer.
pub fn disks() -> io::Result<Vec<Disk>> {
    let list = Devices::of_class(GUID_DEVINTERFACE_DISK)?;
    let mut disks = Vec::new();
    for at in 0.. {
        let Some(device) = list.get(at)? else { break };
        let Ok(device) = device else { continue };
        if let Ok(number) = number_of(&device.path) {
            let model = list.name(&device).unwrap_or_default();
            disks.push(Disk { number, model });
        }
    }
    Ok(disks)
}

fn number_of(path: &OsStr) -> io::Result<u32> {
    // no right to its content is needed for this
    let disk = OpenOptions::new().access_mode(0).open(path)?;
    // SAFETY: the request takes nothing and gives this structure of numbers
    let number: STORAGE_DEVICE_NUMBER =
        unsafe { control(&disk, IOCTL_STORAGE_GET_DEVICE_NUMBER, &()) }?;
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
