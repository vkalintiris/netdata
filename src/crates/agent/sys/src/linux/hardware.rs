// SPDX-License-Identifier: GPL-3.0-or-later
//! What the firmware tells about the machine, from DMI in `/sys`.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::HardwareValue;

/// The most bytes that are read of a value.
const VALUE_MAX: u64 = 255;

/// Where the hardware is described.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct HardwarePaths {
    /// The `/sys` trees to search for DMI, the host's first. Only the first is used to detect server hardware.
    pub sys: Vec<PathBuf>,
    /// The host's `/dev`.
    pub dev: PathBuf,
    /// The product name of machines without DMI.
    pub device_tree_model: PathBuf,
}

/// The hardware of the machine.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Hardware(HardwarePaths);

fn file_of(value: HardwareValue) -> Option<&'static str> {
    use HardwareValue as V;
    Some(match value {
        V::ProductId => return None,
        V::SystemVendor => "sys_vendor",
        V::SystemUuid => "product_uuid",
        V::ProductName => "product_name",
        V::ProductVersion => "product_version",
        V::ProductSku => "product_sku",
        V::ProductFamily => "product_family",
        V::BoardName => "board_name",
        V::BoardVersion => "board_version",
        V::BoardVendor => "board_vendor",
        V::ChassisType => "chassis_type",
        V::ChassisVendor => "chassis_vendor",
        V::ChassisVersion => "chassis_version",
        V::BiosDate => "bios_date",
        V::BiosRelease => "bios_release",
        V::BiosVersion => "bios_version",
        V::BiosVendor => "bios_vendor",
    })
}

/// The entries of `dir` named `prefix` and a number.
fn numbered(dir: &Path, prefix: &str) -> impl Iterator<Item = fs::DirEntry> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(move |e| {
            e.file_name()
                .to_str()
                .and_then(|n| n.strip_prefix(prefix))
                .is_some_and(|n| n.starts_with(|c: char| c.is_ascii_digit()))
        })
}

impl Hardware {
    /// `host_prefix` is empty unless the files of the host are mounted somewhere.
    pub fn new(host_prefix: &str) -> Self {
        let mut sys = vec![PathBuf::from("/sys")];
        if !host_prefix.is_empty() {
            sys.insert(0, PathBuf::from(format!("{host_prefix}/sys")));
        }
        Self(HardwarePaths {
            sys,
            dev: PathBuf::from(format!("{host_prefix}/dev")),
            device_tree_model: PathBuf::from("/proc/device-tree/model"),
        })
    }

    /// Nothing is known of it.
    pub fn unknown() -> Self {
        Self(HardwarePaths::default())
    }

    /// Hardware that files somewhere else describe.
    pub fn at(paths: HardwarePaths) -> Self {
        Self(paths)
    }

    /// A value as the firmware has it, often a placeholder or with bytes of no text.
    pub fn value(&self, value: HardwareValue) -> Option<Vec<u8>> {
        let paths = &self.0;
        let file = file_of(value)?;
        let model = (value == HardwareValue::ProductName).then(|| paths.device_tree_model.clone());
        let file = paths
            .sys
            .iter()
            .flat_map(|sys| {
                ["class/dmi/id", "devices/virtual/dmi/id"].map(|d| sys.join(d).join(file))
            })
            .chain(model)
            .find_map(|path| File::open(path).ok())?;
        let mut data = Vec::new();
        file.take(VALUE_MAX).read_to_end(&mut data).ok()?;
        Some(data)
    }

    /// ECC memory, an IPMI device or more than one CPU socket.
    pub fn is_server(&self) -> bool {
        let paths = &self.0;
        if paths.dev.join("ipmi0").exists() {
            return true;
        }
        let Some(sys) = paths.sys.first() else {
            return false;
        };
        if numbered(&sys.join("devices/system/edac/mc"), "mc")
            .any(|e| e.path().join("ce_count").exists())
        {
            return true;
        }
        let sockets: HashSet<String> = numbered(&sys.join("devices/system/cpu"), "cpu")
            .filter_map(|cpu| {
                fs::read_to_string(cpu.path().join("topology/physical_package_id")).ok()
            })
            .collect();
        sockets.len() > 1
    }
}
