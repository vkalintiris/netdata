// SPDX-License-Identifier: GPL-3.0-or-later
//! What sensors are, which only their names tell: keys of the SMC and names of IOHID. Apple documents neither; the meaning of
//! the keys is what many programs found out on many models.

use nd_sys::macos::smc::Key;

use super::thousandths;
use crate::{ChartDef, Dim, Switch, dim};

/// How the names of IOHID for sensors of the graphics begin.
pub const GRAPHICS_SENSOR: &str = "GPU MTR Temp Sensor";

/// While the graphics have no power, some of their keys are zero and others 4.608 (seen on an M2). Apple allows the use of a
/// Mac from 10 degrees on, and no chip that runs is colder.
const COLDEST_GRAPHICS: f64 = 10.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Temperature,
    Fan,
    Voltage,
    Current,
    Power,
}

const INPUT: &[Dim<f64>] = &[dim("input")
    .scale(1, 1000)
    .absolute(|value| thousandths(*value))];

const SENSOR: ChartDef<f64> = ChartDef {
    type_id: "sensors",
    id: "{}",
    title: "{}",
    dims: INPUT,
    ..ChartDef::LINE
};
static TEMPERATURE: [ChartDef<f64>; 1] = [ChartDef {
    context: "system.hw.sensor.temperature.input",
    family: "Temperature",
    units: "degrees Celsius",
    priority: 70000,
    switch: Switch::YesNo("per sensor temperature charts", false),
    ..SENSOR
}];
static FAN: [ChartDef<f64>; 1] = [ChartDef {
    context: "system.hw.sensor.fan.input",
    family: "Fan",
    units: "rotations per minute",
    priority: 70005,
    switch: Switch::YesNo("per sensor fan charts", true),
    dims: &[dim("input").absolute(|rpm: &f64| (rpm.round() as i64).into())],
    ..SENSOR
}];
static VOLTAGE: [ChartDef<f64>; 1] = [ChartDef {
    context: "system.hw.sensor.voltage.input",
    family: "Voltage",
    units: "V",
    priority: 70002,
    switch: Switch::YesNo("per sensor voltage charts", false),
    ..SENSOR
}];
static CURRENT: [ChartDef<f64>; 1] = [ChartDef {
    context: "system.hw.sensor.current.input",
    family: "Current",
    units: "A",
    priority: 70003,
    switch: Switch::YesNo("per sensor current charts", false),
    ..SENSOR
}];
static POWER: [ChartDef<f64>; 1] = [ChartDef {
    context: "system.hw.sensor.power.input",
    family: "Power",
    units: "W",
    priority: 70006,
    switch: Switch::YesNo("per sensor power charts", false),
    ..SENSOR
}];

impl Kind {
    pub const ALL: [Self; 5] = [
        Self::Temperature,
        Self::Fan,
        Self::Voltage,
        Self::Current,
        Self::Power,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Temperature => "temperature",
            Self::Fan => "fan",
            Self::Voltage => "voltage",
            Self::Current => "current",
            Self::Power => "power",
        }
    }

    /// The chart of one sensor.
    pub fn charts(self) -> &'static [ChartDef<f64>; 1] {
        match self {
            Self::Temperature => &TEMPERATURE,
            Self::Fan => &FAN,
            Self::Voltage => &VOLTAGE,
            Self::Current => &CURRENT,
            Self::Power => &POWER,
        }
    }

    fn chart(self) -> &'static ChartDef<f64> {
        let [chart] = self.charts();
        chart
    }
    pub fn family(self) -> &'static str {
        self.chart().family
    }
    pub fn units(self) -> &'static str {
        self.chart().units
    }

    /// Whether a sensor can measure this.
    pub fn accepts(self, value: f64) -> bool {
        match self {
            Self::Temperature => (-40.0..=150.0).contains(&value),
            Self::Fan => (0.0..=30_000.0).contains(&value),
            Self::Voltage => (0.0..=1000.0).contains(&value),
            Self::Current => (-10_000.0..=10_000.0).contains(&value),
            Self::Power => (0.0..=10_000.0).contains(&value),
        }
    }

    /// The same for a key of the SMC. A temperature of exactly zero is a key without a sensor, and graphics without power
    /// have no temperature.
    pub fn accepts_from(self, key: Key, value: f64) -> bool {
        self.accepts(value)
            && !(self == Self::Temperature && value == 0.0)
            && !(is_graphics_temperature(key) && value < COLDEST_GRAPHICS)
    }

    /// `None` for the many keys that are no sensors.
    pub fn of_key(Key(key): Key) -> Option<Self> {
        match key {
            [b'T', ..] => Some(Self::Temperature),
            [b'F', b'0'..=b'9', b'A', b'c'] => Some(Self::Fan),
            [b'V', ..] => Some(Self::Voltage),
            [b'I', ..] => Some(Self::Current),
            [b'P', ..] => Some(Self::Power),
            _ => None,
        }
    }
}

/// `TG` is the battery on Apple Silicon, where IOHID calls these keys its gas gauge.
pub fn is_graphics_temperature(Key(key): Key) -> bool {
    key.starts_with(b"Tg")
}

pub fn is_graphics_power(Key(key): Key) -> bool {
    key.starts_with(b"Pg") || key.starts_with(b"PG")
}

/// Whether a power contains others, or is a limit: of the whole system (`PSTR`), of its input (`PDTR`), and limits of the
/// power manager (`PHP*`, `PMVC`). Such a one is a sensor, but no part of a sum.
pub fn is_total(Key(key): Key) -> bool {
    matches!(&key, b"PSTR" | b"PDTR" | b"PMVC" | [b'P', b'H', b'P', _])
}

/// The part of the machine that the second letter of a key stands for.
pub fn subsystem_of_key(kind: Kind, Key(key): Key) -> &'static str {
    let [_, part, ..] = key;
    match (kind, part.to_ascii_lowercase()) {
        (Kind::Fan, _) => "fan",
        (Kind::Temperature, _) if part == b'G' => "battery",
        (Kind::Temperature, b'a') => "ambient",
        (Kind::Temperature, b'b') => "battery",
        (Kind::Temperature, b'd' | b'n' | b's') | (Kind::Power, b's') => "soc",
        (Kind::Temperature, b'h') => "storage",
        (Kind::Temperature, b'w') => "wireless",
        (Kind::Temperature, b'z') => "power",
        (Kind::Temperature | Kind::Power, b'c' | b'p') => "cpu",
        (Kind::Temperature | Kind::Power, b'g') => "gpu",
        (Kind::Temperature | Kind::Power, b'm') => "memory",
        (Kind::Power, _) => "power",
        _ => "hardware",
    }
}

pub fn label_of_key(kind: Kind, key: Key) -> String {
    let [_, part, ..] = key.0;
    let label = match (kind, part) {
        (Kind::Fan, number) => {
            return format!("Fan {} Current Speed", char::from(number));
        }
        (Kind::Temperature, b'g') => "GPU Die Temperature",
        (Kind::Temperature, b'c') => "CPU Core Temperature",
        (Kind::Temperature, b'p') => "CPU Proximity Temperature",
        (Kind::Temperature, b'm') => "Memory Temperature",
        (Kind::Temperature, b's') => "SoC Temperature",
        (Kind::Power, b'G') => "GPU Power",
        (Kind::Power, b'C') => "CPU Power",
        _ => return format!("SMC {key} {}", kind.family()),
    };
    label.into()
}

/// The part of the machine in the name that IOHID has for a temperature.
pub fn subsystem_of_product(product: &str) -> &'static str {
    let product = product.to_ascii_lowercase();
    let begins = |with: &str| product.starts_with(with);
    let has = |wanted: &[&str]| {
        product
            .split(|letter: char| !letter.is_ascii_alphanumeric())
            .any(|word| wanted.contains(&word))
    };
    if has(&["gpu"]) {
        "gpu"
    } else if begins("nand") || has(&["ssd", "nvme"]) {
        "storage"
    } else if begins("pmu") || begins("sacc") || has(&["soc", "pmgr"]) {
        "soc"
    } else if has(&["cpu"]) || begins("eacc") || begins("pacc") {
        "cpu"
    } else if begins("macc") || has(&["dram", "memory"]) {
        "memory"
    } else if has(&["ambient"]) {
        "ambient"
    } else if has(&["battery"]) {
        "battery"
    } else if has(&["airport", "wireless", "rf"]) {
        "wireless"
    } else if product.contains("power delivery") || begins("pd ") {
        "power"
    } else {
        "thermal"
    }
}

/// A constant with which the power manager calibrates its sensors, as `PMU tcal`. It measures nothing.
pub fn is_calibration(product: &str) -> bool {
    product.starts_with("PMU") && product.ends_with(" tcal")
}

/// An input of the power manager, as `PMU tdev1`. One without a sensor shows some degrees below zero.
pub fn is_open_input(product: &str, celsius: f64) -> bool {
    product.starts_with("PMU") && product.contains(" tdev") && celsius < 0.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_tell_what_they_are() {
        let about = |key: &[u8; 4]| {
            let key = Key(*key);
            let kind = Kind::of_key(key)?;
            Some((
                kind.name(),
                subsystem_of_key(kind, key),
                label_of_key(kind, key),
            ))
        };
        let is = |kind, subsystem, label: &str| Some((kind, subsystem, label.to_owned()));
        assert_eq!(
            about(b"Tp01"),
            is("temperature", "cpu", "CPU Proximity Temperature")
        );
        assert_eq!(
            about(b"Tg05"),
            is("temperature", "gpu", "GPU Die Temperature")
        );
        assert_eq!(
            about(b"TG0B"),
            is("temperature", "battery", "SMC TG0B Temperature")
        );
        assert_eq!(
            about(b"TR2d"),
            is("temperature", "hardware", "SMC TR2d Temperature")
        );
        assert_eq!(about(b"F1Ac"), is("fan", "fan", "Fan 1 Current Speed"));
        assert_eq!(about(b"F1Mx"), None);
        assert_eq!(
            about(b"VP0R"),
            is("voltage", "hardware", "SMC VP0R Voltage")
        );
        assert_eq!(about(b"PCPT"), is("power", "cpu", "CPU Power"));
        assert_eq!(about(b"PSTR"), is("power", "soc", "SMC PSTR Power"));
        assert_eq!(about(b"B0AC"), None);
        assert!(is_total(Key(*b"PHPB")) && !is_total(Key(*b"PHBB")));
    }

    #[test]
    fn names_tell_the_part_of_the_machine() {
        for (product, subsystem) in [
            ("GPU MTR Temp Sensor1", "gpu"),
            ("NAND CH0 temp", "storage"),
            ("PMU2 tdie3", "soc"),
            ("SOC MTR Temp Sensor0", "soc"),
            ("pACC MTR Temp Sensor2", "cpu"),
            ("gas gauge battery", "battery"),
            ("RF Module", "wireless"),
            ("Surf board", "thermal"),
            ("als-temp", "thermal"),
        ] {
            assert_eq!(subsystem_of_product(product), subsystem, "{product}");
        }
        assert!(is_calibration("PMU2 tcal") && !is_calibration("PMU tdie1"));
        assert!(is_open_input("PMU tdev1", -1.5) && !is_open_input("PMU tdev2", 30.0));
    }

    #[test]
    fn some_values_are_none() {
        let is_one = |kind: Kind, key, value| kind.accepts_from(Key(key), value);
        assert!(Kind::Temperature.accepts(0.0));
        assert!(!is_one(Kind::Temperature, *b"Tz11", 0.0));
        assert!(!is_one(Kind::Temperature, *b"Tg0f", 4.608));
        assert!(is_one(Kind::Temperature, *b"Tg0f", 40.0));
        assert!(is_one(Kind::Temperature, *b"Ta09", 4.608));
        assert!(is_one(Kind::Power, *b"PZC0", 0.0));
        assert!(!Kind::Voltage.accepts(f64::NAN) && !Kind::Voltage.accepts(-0.1));
    }
}
