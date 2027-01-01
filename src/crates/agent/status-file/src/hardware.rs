// SPDX-License-Identifier: GPL-3.0-or-later
//! The hardware identification of the machine, from what its firmware tells.

use nd_sys::{Hardware, HardwareValue as V};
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
    pub(crate) fn read(hardware: &Hardware) -> Dmi {
        // `max` is what C keeps of each value
        let field = |value: V, max: usize| {
            let mut text = clean(&hardware.value(value).unwrap_or_default());
            text.truncate(max);
            text
        };
        let get = |value| field(value, 63);
        let product = get(V::ProductName);
        let id = Some(get(V::ProductId)).filter(|id| !id.is_empty());
        Dmi {
            sys: Sys {
                vendor: get(V::SystemVendor),
                uuid: get(V::SystemUuid),
            },
            product: DmiProduct {
                id: id.unwrap_or_else(|| product.clone()),
                name: product,
                version: get(V::ProductVersion),
                sku: get(V::ProductSku),
                family: get(V::ProductFamily),
            },
            board: Board {
                name: get(V::BoardName),
                version: get(V::BoardVersion),
                vendor: get(V::BoardVendor),
            },
            chassis: Chassis {
                kind: field(V::ChassisType, 15),
                vendor: get(V::ChassisVendor),
                version: get(V::ChassisVersion),
            },
            bios: Bios {
                date: field(V::BiosDate, 15),
                release: get(V::BiosRelease),
                version: get(V::BiosVersion),
                vendor: get(V::BiosVendor),
            },
        }
    }
}
