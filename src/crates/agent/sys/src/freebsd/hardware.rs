// SPDX-License-Identifier: GPL-3.0-or-later
//! What the firmware tells about the machine: the loader leaves it in the environment of the kernel, `kenv`.

use std::ffi::{CStr, c_int};
use std::path::PathBuf;

use super::sysctl;
use crate::HardwareValue;

/// The hardware of the machine.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Hardware {
    /// The `/dev` with the devices of the machine, `None` when nothing is known of it.
    dev: Option<PathBuf>,
}

fn name_of(value: HardwareValue) -> Option<&'static CStr> {
    use HardwareValue as V;
    Some(match value {
        V::ProductId => return None,
        V::SystemVendor => c"smbios.system.maker",
        V::SystemUuid => c"smbios.system.uuid",
        V::ProductName => c"smbios.system.product",
        V::ProductVersion => c"smbios.system.version",
        V::ProductSku => c"smbios.system.sku",
        V::ProductFamily => c"smbios.system.family",
        V::BoardName => c"smbios.planar.product",
        V::BoardVersion => c"smbios.planar.version",
        V::BoardVendor => c"smbios.planar.maker",
        V::ChassisType => c"smbios.chassis.type",
        V::ChassisVendor => c"smbios.chassis.maker",
        V::ChassisVersion => c"smbios.chassis.version",
        V::BiosDate => c"smbios.bios.reldate",
        V::BiosRelease => c"smbios.bios.release",
        V::BiosVersion => c"smbios.bios.version",
        V::BiosVendor => c"smbios.bios.vendor",
    })
}

fn kenv(name: &CStr) -> Option<Vec<u8>> {
    const SIZE: c_int = libc::KENV_MVALLEN + 1;
    let mut value = vec![0u8; SIZE as usize];
    // SAFETY: the name ends in zero, and there is room for `SIZE` bytes
    let size = unsafe {
        libc::kenv(
            libc::KENV_GET,
            name.as_ptr(),
            value.as_mut_ptr().cast(),
            SIZE,
        )
    };
    value.truncate(usize::try_from(size).ok()?);
    Some(value)
}

impl Hardware {
    /// `host_prefix` is empty unless the files of the host are mounted somewhere.
    pub fn new(host_prefix: &str) -> Self {
        Self {
            dev: Some(PathBuf::from(format!("{host_prefix}/dev"))),
        }
    }

    /// Nothing is known of it.
    pub fn unknown() -> Self {
        Self { dev: None }
    }

    /// A value as the firmware has it, often a placeholder or with bytes of no text.
    pub fn value(&self, value: HardwareValue) -> Option<Vec<u8>> {
        self.dev.as_ref()?;
        kenv(name_of(value)?).or_else(|| {
            // without firmware that tells it, the processor stands for the machine
            let is_product = value == HardwareValue::ProductName;
            is_product.then(|| sysctl::bytes(c"hw.model").ok())?
        })
    }

    /// Whether it has an IPMI device.
    pub fn is_server(&self) -> bool {
        self.dev
            .as_ref()
            .is_some_and(|dev| dev.join("ipmi0").exists())
    }
}
