// SPDX-License-Identifier: GPL-3.0-or-later
//! What the firmware tells about the machine.

use windows_sys::Win32::System::SystemInformation::{GetSystemFirmwareTable, RSMB};

use crate::{HardwareValue, smbios};

/// The hardware of the machine.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Hardware {
    /// The tables of the firmware, empty when nothing is known of it.
    table: Vec<u8>,
}

fn firmware_table() -> Option<Vec<u8>> {
    // SAFETY: without a buffer it only tells the size
    let size = unsafe { GetSystemFirmwareTable(RSMB, 0, std::ptr::null_mut(), 0) };
    let mut table = vec![0; usize::try_from(size).ok()?];
    // SAFETY: the buffer has `size` bytes
    let filled = unsafe { GetSystemFirmwareTable(RSMB, 0, table.as_mut_ptr(), size) };
    (filled > 0 && filled <= size).then(|| {
        table.truncate(filled as usize);
        table
    })
}

impl Hardware {
    /// The prefix is for containers that have the files of the host; there are none here.
    pub fn new(_host_prefix: &str) -> Self {
        Self {
            table: firmware_table().unwrap_or_default(),
        }
    }

    /// Nothing is known of it.
    pub fn unknown() -> Self {
        Self { table: Vec::new() }
    }

    /// A value as the firmware has it, often a placeholder or with bytes of no text.
    pub fn value(&self, value: HardwareValue) -> Option<Vec<u8>> {
        smbios::value(&self.table, value)
    }

    /// Whether there is a device that only servers have. Here only the values tell it.
    pub fn is_server(&self) -> bool {
        false
    }
}
