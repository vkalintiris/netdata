// SPDX-License-Identifier: GPL-3.0-or-later
//! What the machine is, from the registry of IOKit: no program is run, and there is no table of models that would age.

use super::{iokit, machine, sysctl};
use crate::HardwareValue;

/// Where the boot loader describes the machine and itself.
const PRODUCT: &str = "IODeviceTree:/product";
const CHOSEN: &str = "IODeviceTree:/chosen";

/// "Apple Inc." in the registry. The agent in C shortens it to this, and reports of crashes are grouped by the name.
const MAKER: &str = "Apple";

/// The hardware of the machine. Its values are read from IOKit, so not in a child after a `fork`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Hardware {
    is_known: bool,
}

/// The number that SMBIOS has for the form of a machine, by the name of the product.
fn chassis_type(product: &str) -> &'static str {
    let forms = [("MacBook", "9"), ("Mac mini", "35"), ("iMac", "13")];
    let form = forms.iter().find(|(name, _)| product.starts_with(name));
    form.map_or("3", |(_, number)| number)
}

/// The name that Apple sells it by, such as "MacBook Air (M2, 2022)". A virtual machine has none, only its id.
fn product_name() -> Option<String> {
    let named = iokit::entry(PRODUCT).and_then(|product| product.property("product-name"));
    named
        .and_then(|name| name.text().map(str::to_owned))
        .filter(|name| !name.is_empty())
        .or_else(product_id)
}

/// Such as "Mac14,2", or "VirtualMac2,1" in a virtual machine.
fn product_id() -> Option<String> {
    sysctl::text(c"hw.model")
}

fn firmware() -> Option<String> {
    let version = iokit::entry(CHOSEN)?.property("system-firmware-version")?;
    version.text().map(str::to_owned)
}

impl Hardware {
    /// The files of a host that are mounted somewhere would not help.
    pub fn new(_host_prefix: &str) -> Self {
        Self { is_known: true }
    }

    /// Nothing is known of it.
    pub fn unknown() -> Self {
        Self { is_known: false }
    }

    /// A value as the system has it. Serial numbers are not among them.
    pub fn value(&self, value: HardwareValue) -> Option<Vec<u8>> {
        use HardwareValue as V;
        if !self.is_known {
            return None;
        }
        let text = match value {
            V::SystemVendor | V::BoardVendor | V::ChassisVendor | V::BiosVendor => {
                Some(MAKER.to_owned())
            }
            V::SystemUuid => machine::hardware_uuid(),
            V::ProductId => product_id(),
            V::ProductName => product_name(),
            V::ChassisType => product_name().map(|name| chassis_type(&name).to_owned()),
            V::BiosVersion => firmware(),
            V::ProductVersion
            | V::ProductSku
            | V::ProductFamily
            | V::BoardName
            | V::BoardVersion
            | V::ChassisVersion
            | V::BiosDate
            | V::BiosRelease => None,
        };
        text.map(String::into_bytes)
    }

    /// Whether there is a device that only servers have: no Mac has one.
    pub fn is_server(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_machine_has_a_maker_and_a_model() {
        let hardware = Hardware::new("");
        let text = |value| String::from_utf8(hardware.value(value).unwrap()).unwrap();
        assert_eq!(text(HardwareValue::SystemVendor), "Apple");
        assert!(text(HardwareValue::ProductId).contains(','));
        assert!(text(HardwareValue::ProductName).contains("Mac"));
        assert_eq!(text(HardwareValue::SystemUuid).len(), 36);
        // the loader of a virtual machine may not tell it
        let firmware = hardware.value(HardwareValue::BiosVersion);
        assert!(firmware.is_none_or(|version| version.is_ascii() && !version.is_empty()));
        assert_eq!(Hardware::unknown().value(HardwareValue::ProductName), None);
    }

    #[test]
    fn the_form_is_in_the_name() {
        for (name, number) in [
            ("MacBook Air (M2, 2022)", "9"),
            ("Mac mini (2024)", "35"),
            ("iMac (24-inch, 2023)", "13"),
            ("Mac Studio (2023)", "3"),
            ("VirtualMac2,1", "3"),
        ] {
            assert_eq!(chassis_type(name), number, "{name}");
        }
    }
}
