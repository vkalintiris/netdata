// SPDX-License-Identifier: GPL-3.0-or-later
//! The hardware identification of the machine, from DMI.

use std::fs::File;
use std::io::Read;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Sys {
    pub(crate) vendor: String,
    pub(crate) uuid: String,
}

#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct DmiProduct {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) sku: String,
    pub(crate) family: String,
}

#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Board {
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) vendor: String,
}

#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Chassis {
    /// The SMBIOS chassis type number.
    #[serde(rename = "type")]
    pub(crate) kind: String,
    pub(crate) vendor: String,
    pub(crate) version: String,
}

#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Bios {
    pub(crate) date: String,
    pub(crate) release: String,
    pub(crate) version: String,
    pub(crate) vendor: String,
}

/// The `hw` object of the status file.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Dmi {
    pub(crate) sys: Sys,
    pub(crate) product: DmiProduct,
    pub(crate) board: Board,
    pub(crate) chassis: Chassis,
    pub(crate) bios: Bios,
}

/// Where the hardware is described.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct HardwarePaths {
    /// The `/sys` trees to search for DMI, the host's first. Only the first is used to detect server hardware.
    pub sys: Vec<PathBuf>,
    /// The host's `/dev`.
    pub dev: PathBuf,
    /// The product name of machines without DMI.
    pub device_tree_model: PathBuf,
}

impl HardwarePaths {
    /// The paths for a host prefix, which is empty unless the host is mounted somewhere.
    pub fn new(host_prefix: &str) -> Self {
        let mut sys = vec![PathBuf::from("/sys")];
        if !host_prefix.is_empty() {
            sys.insert(0, PathBuf::from(format!("{host_prefix}/sys")));
        }
        Self {
            sys,
            dev: PathBuf::from(format!("{host_prefix}/dev")),
            device_tree_model: PathBuf::from("/proc/device-tree/model"),
        }
    }
}

/// Values that manufacturers leave in place of real ones.
const PLACEHOLDERS: &[&str] = &[
    "$(DEFAULT_STRING)",
    "(null)",
    "0123456789",
    "Chassis Manufacture",
    "Chassis Manufacturer",
    "Chassis Version",
    "Default string",
    "N/A",
    "NA",
    "NOT SPECIFIED",
    "No Enclosure",
    "None Provided",
    "None",
    "OEM Chassis Manufacturer",
    "OEM Default string000",
    "OEM",
    "OEM_MB",
    "SKU",
    "SYSTEM_MANUFACTURER",
    "SmbiosType1_SystemManufacturer",
    "SmbiosType2_BoardManufacturer",
    "Standard",
    "System Product Name",
    "System UUID",
    "System Version",
    "System manufacturer",
    "TBD by OEM",
    "TBD",
    "To be filled by O.E.M.",
    "Type2 - Board Manufacturer",
    "Type2 - Board Vendor Name1",
    "Unknow",
    "Unknown",
    "XXXXX",
    "default",
    "empty",
    "unspecified",
    "x.x",
];

/// Printable ASCII with single spaces, or nothing for placeholders and values without letters or digits.
fn clean(raw: &[u8]) -> String {
    let text: String = raw
        .iter()
        .take_while(|&&b| b != 0)
        .map(|&b| {
            if b.is_ascii_graphic() {
                char::from(b)
            } else {
                ' '
            }
        })
        .collect();
    let value = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if !value.bytes().any(|b| b.is_ascii_alphanumeric())
        || PLACEHOLDERS.iter().any(|p| value.eq_ignore_ascii_case(p))
    {
        return String::new();
    }
    value
}

impl Dmi {
    pub(crate) fn read(paths: &HardwarePaths) -> Dmi {
        // `max` is what C keeps of each value
        let field = |name: &str, max: usize, other: Option<&PathBuf>| {
            let found = paths
                .sys
                .iter()
                .flat_map(|sys| {
                    ["class/dmi/id", "devices/virtual/dmi/id"].map(|d| sys.join(d).join(name))
                })
                .chain(other.cloned())
                .find_map(|path| File::open(path).ok());
            let mut data = Vec::new();
            match found.map(|f| f.take(255).read_to_end(&mut data)) {
                Some(Ok(_)) => {
                    let mut value = clean(&data);
                    value.truncate(max);
                    value
                }
                _ => String::new(),
            }
        };
        let get = |name: &str| field(name, 63, None);
        let product = field("product_name", 63, Some(&paths.device_tree_model));
        Dmi {
            sys: Sys {
                vendor: get("sys_vendor"),
                uuid: get("product_uuid"),
            },
            product: DmiProduct {
                id: product.clone(),
                name: product,
                version: get("product_version"),
                sku: get("product_sku"),
                family: get("product_family"),
            },
            board: Board {
                name: get("board_name"),
                version: get("board_version"),
                vendor: get("board_vendor"),
            },
            chassis: Chassis {
                kind: field("chassis_type", 15, None),
                vendor: get("chassis_vendor"),
                version: get("chassis_version"),
            },
            bios: Bios {
                date: field("bios_date", 15, None),
                release: get("bios_release"),
                version: get("bios_version"),
                vendor: get("bios_vendor"),
            },
        }
    }
}
