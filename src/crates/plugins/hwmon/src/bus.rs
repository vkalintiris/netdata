// SPDX-License-Identifier: GPL-3.0-or-later
//! The bus that a chip sits on, read from the name and subsystem of its device, and the name of the
//! chip that follows from it (`coretemp-isa-0000`). Users write these names into `sensors.conf` and
//! they are part of chart ids, so they must be those of `sensors(1)`.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BusKind {
    I2c,
    Isa,
    Pci,
    Spi,
    Virtual,
    Acpi,
    Hid,
    Mdio,
    Scsi,
    Sdio,
}

impl BusKind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            BusKind::I2c => "i2c",
            BusKind::Isa => "isa",
            BusKind::Pci => "pci",
            BusKind::Spi => "spi",
            BusKind::Virtual => "virtual",
            BusKind::Acpi => "acpi",
            BusKind::Hid => "hid",
            BusKind::Mdio => "mdio",
            BusKind::Scsi => "scsi",
            BusKind::Sdio => "sdio",
        }
    }

    pub(crate) fn from_name(name: &str) -> Option<BusKind> {
        use BusKind::*;
        [I2c, Isa, Pci, Spi, Virtual, Acpi, Hid, Mdio, Scsi, Sdio]
            .into_iter()
            .find(|kind| kind.name() == name)
    }

    /// Whether there can be several buses of this kind, told apart by a number.
    pub(crate) fn numbered(self) -> bool {
        matches!(
            self,
            BusKind::I2c | BusKind::Spi | BusKind::Hid | BusKind::Scsi
        )
    }
}

/// Where a chip is: bus, number of the bus, address on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bus {
    pub kind: BusKind,
    /// 0 for buses that have no number.
    pub number: u32,
    /// For SDIO, the card and the function: `card << 16 | function`.
    pub address: u32,
}

impl Bus {
    pub(crate) const VIRTUAL: Bus = Bus {
        kind: BusKind::Virtual,
        number: 0,
        address: 0,
    };

    pub(crate) fn chip_id(&self, driver: &str) -> String {
        let Bus {
            kind,
            number,
            address,
        } = *self;
        let bus = kind.name();
        match kind {
            BusKind::Isa | BusKind::Pci => format!("{driver}-{bus}-{address:04x}"),
            BusKind::I2c => format!("{driver}-{bus}-{number}-{address:02x}"),
            BusKind::Spi | BusKind::Hid | BusKind::Scsi => {
                format!("{driver}-{bus}-{number}-{address:x}")
            }
            BusKind::Virtual | BusKind::Acpi | BusKind::Mdio => {
                format!("{driver}-{bus}-{address:x}")
            }
            BusKind::Sdio => format!(
                "{driver}-{bus}-{number}:{:04x}:{:x}",
                address >> 16,
                address & 0xffff
            ),
        }
    }
}

/// The bus of a device with this name in this subsystem (`None`: the kernel does not tell). `None`
/// as result: this device says nothing, its parent may.
///
/// `is_isa_adapter` tells whether an i2c adapter number stands for the ISA bus, as old drivers did.
pub(crate) fn classify(
    device: &str,
    subsystem: Option<&str>,
    is_isa_adapter: impl Fn(u32) -> bool,
) -> Option<Bus> {
    let is = |name: &str| subsystem.is_none_or(|s| s == name);
    let at = |kind, number, address| {
        Some(Bus {
            kind,
            number,
            address,
        })
    };

    if is("i2c")
        && let Some((number, address)) = i2c_device(device)
    {
        return if number == 9191 || is_isa_adapter(number) {
            at(BusKind::Isa, 0, address)
        } else {
            at(BusKind::I2c, number, address)
        };
    }
    if is("spi")
        && let Some((number, address)) = spi_device(device)
    {
        return at(BusKind::Spi, number, address);
    }
    if is("pci")
        && let Some(address) = pci_device(device)
    {
        return at(BusKind::Pci, 0, address);
    }
    if is("platform") || subsystem == Some("of_platform") {
        return at(BusKind::Isa, 0, platform_address(device));
    }

    match subsystem? {
        "acpi" => at(BusKind::Acpi, 0, 0),
        "hid" => {
            let (number, address) = hid_device(device)?;
            at(BusKind::Hid, number, address)
        }
        "mdio_bus" => {
            let address = device
                .split_once(':')
                .and_then(|(_, rest)| number(rest, 10))
                .map_or(0, |(address, _)| address);
            at(BusKind::Mdio, 0, address)
        }
        "scsi" => {
            let (number, address) = scsi_device(device)?;
            at(BusKind::Scsi, number, address)
        }
        "sdio" => {
            let (number, address) = sdio_device(device.strip_prefix("mmc")?)?;
            at(BusKind::Sdio, number, address)
        }
        _ => None,
    }
}

/// A number at the start of the text, and the rest. What follows a number does not matter, as the
/// kernel appends things to some device names.
fn number(text: &str, radix: u32) -> Option<(u32, &str)> {
    let end = text
        .find(|c: char| !c.is_digit(radix))
        .unwrap_or(text.len());
    let (digits, rest) = text.split_at_checked(end)?;
    Some((u32::from_str_radix(digits, radix).ok()?, rest))
}

fn after(text: &str, separator: char, radix: u32) -> Option<(u32, &str)> {
    number(text.strip_prefix(separator)?, radix)
}

/// `1-004c`
fn i2c_device(name: &str) -> Option<(u32, u32)> {
    let (bus, rest) = number(name, 10)?;
    let (address, _) = after(rest, '-', 16)?;
    Some((bus, address))
}

/// `spi0.1`
fn spi_device(name: &str) -> Option<(u32, u32)> {
    let (bus, rest) = number(name.strip_prefix("spi")?, 10)?;
    let (address, _) = after(rest, '.', 10)?;
    Some((bus, address))
}

/// `0000:00:18.3`: domain, bus, slot, function.
fn pci_device(name: &str) -> Option<u32> {
    let (domain, rest) = number(name, 16)?;
    let (bus, rest) = after(rest, ':', 16)?;
    let (slot, rest) = after(rest, ':', 16)?;
    let (function, _) = after(rest, '.', 16)?;
    Some(
        domain
            .wrapping_shl(16)
            .wrapping_add(bus.wrapping_shl(8))
            .wrapping_add(slot.wrapping_shl(3))
            .wrapping_add(function),
    )
}

/// `nct6775.656` is at 656; a name without such an end is at 0.
fn platform_address(name: &str) -> u32 {
    let end = name
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .unwrap_or(name.len());
    name.get(end..)
        .filter(|_| end > 0)
        .and_then(|rest| rest.strip_prefix(['.', ':']))
        .and_then(|rest| number(rest, 10))
        .map_or(0, |(address, _)| address)
}

/// `0003:1B1C:1C05.0001`: bus, vendor, product, number.
fn hid_device(name: &str) -> Option<(u32, u32)> {
    let (bus, rest) = number(name, 16)?;
    let (_, rest) = after(rest, ':', 16)?;
    let (_, rest) = after(rest, ':', 16)?;
    let (id, _) = after(rest, '.', 16)?;
    Some((bus, id))
}

/// `2:0:1:0`: host, channel, target, unit.
fn scsi_device(name: &str) -> Option<(u32, u32)> {
    let (host, rest) = number(name, 10)?;
    let (channel, rest) = after(rest, ':', 10)?;
    let (target, rest) = after(rest, ':', 10)?;
    let (unit, _) = after(rest, ':', 16)?;
    let address = channel
        .wrapping_shl(8)
        .wrapping_add(target.wrapping_shl(4))
        .wrapping_add(unit);
    Some((host, address))
}

/// `1:0001:1` of the device `mmc1:0001:1`: host, card, function.
pub(crate) fn sdio_device(name: &str) -> Option<(u32, u32)> {
    let (host, rest) = number(name, 10)?;
    let (card, rest) = after(rest, ':', 16)?;
    let (function, rest) = after(rest, ':', 16)?;
    rest.is_empty()
        .then_some((host, card.wrapping_shl(16) | (function & 0xffff)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_as_sensors_prints_them() {
        let cases = [
            ("coretemp.0", Some("platform"), "x-isa-0000"),
            ("nct6775.656", Some("platform"), "x-isa-0290"),
            ("thinkpad_hwmon", Some("platform"), "x-isa-0000"),
            ("eeepc-wmi", Some("of_platform"), "x-isa-0000"),
            ("0000:00:18.3", Some("pci"), "x-pci-00c3"),
            ("0000:09:00.0", Some("pci"), "x-pci-0900"),
            ("1-004c", Some("i2c"), "x-i2c-1-4c"),
            ("9191-0290", Some("i2c"), "x-isa-0290"),
            ("spi0.1", Some("spi"), "x-spi-0-1"),
            ("PNP0C0A:00", Some("acpi"), "x-acpi-0"),
            ("0003:1B1C:1C05.000A", Some("hid"), "x-hid-3-a"),
            ("stmmac-0:07", Some("mdio_bus"), "x-mdio-7"),
            ("2:1:3:0", Some("scsi"), "x-scsi-2-130"),
            ("mmc1:0001:1", Some("sdio"), "x-sdio-1:0001:1"),
            ("0000:00:18.3", None, "x-pci-00c3"),
            ("something", None, "x-isa-0000"),
        ];
        for (device, subsystem, id) in cases {
            let bus = classify(device, subsystem, |_| false);
            assert_eq!(bus.map(|b| b.chip_id("x")).as_deref(), Some(id), "{device}");
        }
    }

    #[test]
    fn some_devices_leave_the_bus_to_their_parent() {
        for (device, subsystem) in [("nvme0", "nvme"), ("BAT0", "power_supply"), ("x", "hid")] {
            assert_eq!(classify(device, Some(subsystem), |_| false), None);
        }
    }
}
