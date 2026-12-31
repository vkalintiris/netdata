// SPDX-License-Identifier: GPL-3.0-or-later
//! What a sensor is: the name of its type, the part of the machine that it belongs to, and the chart for its unit.

use std::sync::LazyLock;

use nd_text::{PrefixMode, SimplePattern, pattern::Separators};

use crate::bmc::units;

/// The first matching line decides, so the order matters.
const COMPONENT_BY_NAME: [(&str, &str); 13] = [
    (
        "*DIMM*|*_DIM*|*VTT*|*VDDQ*|*ECC*|*MEM*CRC*|*MEM*BD*",
        "Memory Module",
    ),
    (
        "*CPU*|SOC_*|*VDDCR*|P*_VDD*|*_DTS|*VCORE*|*PROC*",
        "Processor",
    ),
    ("IPU*", "Image Processor"),
    ("M2_*|*SSD*|*HSC*|*HDD*|*NVME*", "Storage"),
    ("MB_*|*PCH*|*VBAT*|*I/O*BD*|*IO*BD*", "Motherboard"),
    ("Watchdog|SEL|SYS_*|*CHASSIS*", "System"),
    ("PS*|P_*|*PSU*|*PWR*|*TERMV*|*D2D*", "Power Supply"),
    ("VR_P*|*VRMP*", "Processor"),
    ("*VSB*|*PS*", "Power Supply"),
    ("*MEM*|*MEM*RAID*", "Memory"),
    // after memory, for there is "Memory RAID"
    ("*RAID*", "Storage"),
    ("*PERIPHERAL*|*USB*", "Peripheral"),
    ("*FAN*|*12V*|*VCC*|*PCI*|*CHIPSET*|*AMP*|*BD*", "System"),
];

fn component_of_name(name: &str) -> &'static str {
    static PATTERNS: LazyLock<Vec<(SimplePattern, &str)>> = LazyLock::new(|| {
        COMPONENT_BY_NAME
            .iter()
            .map(|(list, component)| {
                let pattern =
                    SimplePattern::new(list, Separators::Set("|"), PrefixMode::Exact, false);
                (pattern, *component)
            })
            .collect()
    });
    PATTERNS
        .iter()
        .find(|(pattern, _)| pattern.matches(name))
        .map_or("Other", |(_, component)| component)
}

/// The name of each type by its code, and the component when the type alone tells it.
const TYPES: [(&str, Option<&str>); 0x2D] = {
    const SYSTEM: Option<&str> = Some("System");
    [
        ("Reserved", None),
        ("Temperature", None),
        ("Voltage", None),
        ("Current", None),
        ("Fan", None),
        ("Physical Security", SYSTEM),
        ("Platform Security Violation Attempt", SYSTEM),
        ("Processor", Some("Processor")),
        ("Power Supply", Some("Power Supply")),
        ("Power Unit", Some("Power Supply")),
        ("Cooling Device", SYSTEM),
        ("Other Units Based Sensor", None),
        ("Memory", Some("Memory")),
        ("Drive Slot", Some("Storage")),
        ("POST Memory Resize", Some("Memory")),
        ("System Firmware Progress", SYSTEM),
        ("Event Logging Disabled", SYSTEM),
        ("Watchdog 1", SYSTEM),
        ("System Event", SYSTEM),
        ("Critical Interrupt", None),
        ("Button/Switch", SYSTEM),
        ("Module/Board", None),
        ("Microcontroller/Coprocessor", Some("Processor")),
        ("Add In Card", None),
        ("Chassis", SYSTEM),
        ("Chip Set", SYSTEM),
        ("Other Fru", None),
        ("Cable/Interconnect", None),
        ("Terminator", None),
        ("System Boot Initiated", SYSTEM),
        ("Boot Error", SYSTEM),
        ("OS Boot", SYSTEM),
        ("OS Critical Stop", SYSTEM),
        ("Slot/Connector", None),
        ("System ACPI Power State", None),
        ("Watchdog 2", SYSTEM),
        ("Platform Alert", SYSTEM),
        ("Entity Presence", None),
        ("Monitor ASIC/IC", None),
        ("LAN", Some("Network")),
        ("Management Subsystem Health", SYSTEM),
        ("Battery", None),
        ("Session Audit", None),
        ("Version Change", None),
        ("FRU State", None),
    ]
};

/// The name of the type, and the component of the sensor: what its type says, else what its name suggests.
pub fn classify(sensor_type: i32, name: &str) -> (&'static str, &'static str) {
    let known = usize::try_from(sensor_type)
        .ok()
        .and_then(|code| TYPES.get(code));
    let (kind, component) = match (known, sensor_type) {
        (Some(&of_type), _) => of_type,
        (None, crate::bmc::TYPE_UNKNOWN) => ("Unknown", None),
        (None, 0xC0..=0xFF) => ("OEM", None),
        (None, _) => ("Unrecognized", None),
    };
    (kind, component.unwrap_or_else(|| component_of_name(name)))
}

/// The chart of the values of one unit.
#[derive(Debug, PartialEq, Eq)]
pub struct UnitChart {
    /// The unit, as in [`units`].
    pub code: i32,
    /// The chart id after `ipmi.`, where `{}` stands for the key of the sensor.
    pub id: &'static str,
    pub context: &'static str,
    pub title: &'static str,
    pub units: &'static str,
    pub family: &'static str,
    pub dimension: &'static str,
    /// Added to the priority of the sensor charts.
    pub priority: i32,
}

/// The priority offset of a sensor whose unit has no chart of values.
pub const OTHER_PRIORITY: i32 = 80;

macro_rules! unit_charts {
    ($($name:ident: $context:literal, $id:literal, $title:literal, $units:literal, $family:literal, $dimension:literal, $priority:literal;)*) => {
        $(pub const $name: UnitChart = UnitChart {
            code: units::$name,
            id: $id,
            context: $context,
            title: $title,
            units: $units,
            family: $family,
            dimension: $dimension,
            priority: $priority,
        };)*

        /// None for a unit that has no chart of values.
        pub fn unit_chart(code: i32) -> Option<&'static UnitChart> {
            match code {
                $(units::$name => Some(&$name),)*
                _ => None,
            }
        }
    };
}

unit_charts! {
    CELSIUS: "ipmi.sensor_temperature_c", "sensor_temperature_c_{}", "IPMI Sensor Temperature Celsius", "Celsius", "temperatures", "temperature", 10;
    FAHRENHEIT: "ipmi.sensor_temperature_f", "sensor_temperature_f_{}", "IPMI Sensor Temperature Fahrenheit", "Fahrenheit", "temperatures", "temperature", 20;
    VOLTS: "ipmi.sensor_voltage", "sensor_voltage_{}", "IPMI Sensor Voltage", "Volts", "voltages", "voltage", 30;
    AMPS: "ipmi.sensor_ampere", "sensor_ampere_{}", "IPMI Sensor Current", "Amps", "current", "ampere", 40;
    RPM: "ipmi.sensor_fan_speed", "sensor_fan_speed_{}", "IPMI Sensor Fans Speed", "RPM", "fans", "rotations", 50;
    WATTS: "ipmi.sensor_power", "sensor_power_{}", "IPMI Sensor Power", "Watts", "power", "power", 60;
    PERCENT: "ipmi.sensor_reading_percent", "sensor_reading_percent_{}", "IPMI Sensor Reading Percentage", "%", "other", "percentage", 70;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn component_from_the_name() {
        for (name, component) in [
            ("DIMM A1 Temp", "Memory Module"),
            ("CPU1 Temp", "Processor"),
            ("cpu_vcore", "Processor"),
            ("IPU Temp", "Image Processor"),
            ("M2_1 Temp", "Storage"),
            ("Planar VBAT", "Motherboard"),
            ("SEL", "System"),
            ("PSU1 Power", "Power Supply"),
            ("VR_P0 Temp", "Processor"),
            ("MEM Temp", "Memory"),
            ("Memory RAID", "Memory"),
            ("RAID Temp", "Storage"),
            ("USB Cable", "Peripheral"),
            ("Fan 1A Tach", "System"),
            ("Ambient Temp", "Other"),
        ] {
            assert_eq!(classify(1, name).1, component, "{name}");
        }
    }

    #[test]
    fn the_type_wins_over_the_name() {
        assert_eq!(classify(0x08, "CPU"), ("Power Supply", "Power Supply"));
        assert_eq!(classify(0x27, "CPU"), ("LAN", "Network"));
        assert_eq!(classify(0x2C, "x"), ("FRU State", "Other"));
        assert_eq!(classify(0x2D, "x").0, "Unrecognized");
        assert_eq!(classify(0xC0, "x").0, "OEM");
        assert_eq!(classify(0xFFFF, "x").0, "Unknown");
    }
}
