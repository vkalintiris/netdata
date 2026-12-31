// SPDX-License-Identifier: GPL-3.0-or-later
//! What the name of an attribute file says: `temp1_crit_alarm` is the alarm of the critical limit
//! of the first temperature.

/// The sorts of sensors. The order is the order of the sensors of a chip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Voltage,
    Fan,
    Temperature,
    Power,
    Energy,
    Current,
    Humidity,
    Intrusion,
}

impl Kind {
    /// The name that chart ids and tables are built from. `curr` is not a typo.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Voltage => "voltage",
            Kind::Fan => "fan",
            Kind::Temperature => "temperature",
            Kind::Power => "power",
            Kind::Energy => "energy",
            Kind::Current => "curr",
            Kind::Humidity => "humidity",
            Kind::Intrusion => "intrusion",
        }
    }
}

/// What one attribute of a sensor is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Input,
    Average,
    Min,
    Max,
    CriticalMin,
    CriticalMax,
    Cap,
    Emergency,
    Fault,
    Alarm,
    MinAlarm,
    MaxAlarm,
    CriticalMinAlarm,
    CriticalMaxAlarm,
    CapAlarm,
    EmergencyAlarm,
}

/// An attribute file of a chip.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Attribute<'a> {
    /// The part before the first underscore: what `sensors.conf` calls the feature.
    pub feature: &'a str,
    /// `None` for attributes that only an expression of `sensors.conf` can ask for.
    pub kind: Option<Kind>,
    pub channel: u32,
    pub role: Option<Role>,
    /// The number in the file divided by this is the value.
    pub divisor: f64,
    /// Whether `compute` statements apply: to readings and limits, not to flags and settings.
    pub computed: bool,
}

/// How the number in a file is to be taken.
#[derive(Clone, Copy)]
enum Form {
    /// A reading or a limit: scaled like the input of its sensor, subject to `compute`.
    Value,
    /// A flag or a setting: a plain number.
    Flag,
    /// A setting that the kernel shows in thousandths.
    Milli,
}

struct Suffix {
    suffix: &'static str,
    role: Option<Role>,
    form: Form,
}

const fn value(suffix: &'static str, role: Option<Role>) -> Suffix {
    Suffix {
        suffix,
        role,
        form: Form::Value,
    }
}

const fn flag(suffix: &'static str, role: Option<Role>) -> Suffix {
    Suffix {
        suffix,
        role,
        form: Form::Flag,
    }
}

const fn milli(suffix: &'static str) -> Suffix {
    Suffix {
        suffix,
        role: None,
        form: Form::Milli,
    }
}

const VOLTAGE: &[Suffix] = &[
    value("input", Some(Role::Input)),
    value("average", Some(Role::Average)),
    value("min", Some(Role::Min)),
    value("max", Some(Role::Max)),
    value("lcrit", Some(Role::CriticalMin)),
    value("crit", Some(Role::CriticalMax)),
    value("lowest", None),
    value("highest", None),
    flag("alarm", Some(Role::Alarm)),
    flag("min_alarm", Some(Role::MinAlarm)),
    flag("max_alarm", Some(Role::MaxAlarm)),
    flag("lcrit_alarm", Some(Role::CriticalMinAlarm)),
    flag("crit_alarm", Some(Role::CriticalMaxAlarm)),
    flag("beep", None),
];

const FAN: &[Suffix] = &[
    value("input", Some(Role::Input)),
    value("min", Some(Role::Min)),
    value("max", Some(Role::Max)),
    flag("fault", Some(Role::Fault)),
    flag("alarm", Some(Role::Alarm)),
    flag("min_alarm", Some(Role::MinAlarm)),
    flag("max_alarm", Some(Role::MaxAlarm)),
    flag("div", None),
    flag("pulses", None),
    flag("beep", None),
];

const TEMPERATURE: &[Suffix] = &[
    value("input", Some(Role::Input)),
    value("min", Some(Role::Min)),
    value("max", Some(Role::Max)),
    value("lcrit", Some(Role::CriticalMin)),
    value("crit", Some(Role::CriticalMax)),
    value("emergency", Some(Role::Emergency)),
    value("min_hyst", None),
    value("max_hyst", None),
    value("lcrit_hyst", None),
    value("crit_hyst", None),
    value("emergency_hyst", None),
    value("lowest", None),
    value("highest", None),
    flag("fault", Some(Role::Fault)),
    flag("alarm", Some(Role::Alarm)),
    flag("min_alarm", Some(Role::MinAlarm)),
    flag("max_alarm", Some(Role::MaxAlarm)),
    flag("lcrit_alarm", Some(Role::CriticalMinAlarm)),
    flag("crit_alarm", Some(Role::CriticalMaxAlarm)),
    flag("emergency_alarm", Some(Role::EmergencyAlarm)),
    flag("type", None),
    milli("offset"),
    flag("beep", None),
];

const POWER: &[Suffix] = &[
    value("input", Some(Role::Input)),
    value("average", Some(Role::Average)),
    value("min", Some(Role::Min)),
    value("max", Some(Role::Max)),
    value("lcrit", Some(Role::CriticalMin)),
    value("crit", Some(Role::CriticalMax)),
    value("cap", Some(Role::Cap)),
    value("cap_hyst", None),
    value("input_lowest", None),
    value("input_highest", None),
    value("average_lowest", None),
    value("average_highest", None),
    flag("alarm", Some(Role::Alarm)),
    flag("min_alarm", Some(Role::MinAlarm)),
    flag("max_alarm", Some(Role::MaxAlarm)),
    flag("lcrit_alarm", Some(Role::CriticalMinAlarm)),
    flag("crit_alarm", Some(Role::CriticalMaxAlarm)),
    flag("cap_alarm", Some(Role::CapAlarm)),
    milli("average_interval"),
];

const ENERGY: &[Suffix] = &[value("input", Some(Role::Input))];

const CURRENT: &[Suffix] = &[
    value("input", Some(Role::Input)),
    value("average", Some(Role::Average)),
    value("min", Some(Role::Min)),
    value("max", Some(Role::Max)),
    value("lcrit", Some(Role::CriticalMin)),
    value("crit", Some(Role::CriticalMax)),
    value("lowest", None),
    value("highest", None),
    flag("alarm", Some(Role::Alarm)),
    flag("min_alarm", Some(Role::MinAlarm)),
    flag("max_alarm", Some(Role::MaxAlarm)),
    flag("lcrit_alarm", Some(Role::CriticalMinAlarm)),
    flag("crit_alarm", Some(Role::CriticalMaxAlarm)),
    flag("beep", None),
];

const HUMIDITY: &[Suffix] = &[value("input", Some(Role::Input))];

const INTRUSION: &[Suffix] = &[flag("alarm", Some(Role::Alarm)), flag("beep", None)];

/// The core voltage that a processor asks for.
const VID: &[Suffix] = &[milli("vid")];

/// Parses the name of an attribute file; `None` for all that is no sensor attribute.
pub(crate) fn parse(name: &str) -> Option<Attribute<'_>> {
    if name == "beep_enable" {
        return Some(Attribute {
            feature: name,
            kind: None,
            channel: 0,
            role: None,
            divisor: 1.0,
            computed: false,
        });
    }

    let (feature, suffix) = name.split_once('_')?;
    let digits = feature.find(|c: char| c.is_ascii_digit())?;
    let (prefix, number) = feature.split_at(digits);
    let number: u32 = number.parse().ok()?;

    // The kernel counts voltages, VIDs and intrusion switches from 0, all else from 1.
    let (kind, suffixes, first, scale) = match prefix {
        "in" => (Some(Kind::Voltage), VOLTAGE, 0, 1000.0),
        "fan" => (Some(Kind::Fan), FAN, 1, 1.0),
        "temp" => (Some(Kind::Temperature), TEMPERATURE, 1, 1000.0),
        "power" => (Some(Kind::Power), POWER, 1, 1_000_000.0),
        "energy" => (Some(Kind::Energy), ENERGY, 1, 1_000_000.0),
        "curr" => (Some(Kind::Current), CURRENT, 1, 1000.0),
        "humidity" => (Some(Kind::Humidity), HUMIDITY, 1, 1000.0),
        "intrusion" => (Some(Kind::Intrusion), INTRUSION, 0, 1.0),
        "cpu" => (None, VID, 0, 1.0),
        _ => return None,
    };

    // The upper bound keeps a broken driver from making thousands of sensors.
    let channel = number
        .checked_sub(first)
        .filter(|&channel| channel < 1024)?;
    let known = suffixes.iter().find(|known| known.suffix == suffix)?;

    let (divisor, computed) = match known.form {
        Form::Value => (scale, true),
        Form::Flag => (1.0, false),
        Form::Milli => (1000.0, false),
    };

    Some(Attribute {
        feature,
        kind,
        channel,
        role: known.role,
        divisor,
        computed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_and_compute_follow_the_sort_of_the_attribute() {
        let of = |name| parse(name).map(|a| (a.divisor, a.computed));

        assert_eq!(of("in0_input"), Some((1000.0, true)));
        assert_eq!(of("fan1_min"), Some((1.0, true)));
        assert_eq!(of("power1_cap"), Some((1e6, true)));
        assert_eq!(of("power1_average_interval"), Some((1000.0, false)));
        assert_eq!(of("energy1_input"), Some((1e6, true)));
        assert_eq!(of("temp1_offset"), Some((1000.0, false)));
        assert_eq!(of("temp1_alarm"), Some((1.0, false)));
        assert_eq!(of("cpu0_vid"), Some((1000.0, false)));
    }

    #[test]
    fn other_files_are_no_attributes() {
        for name in [
            "name",
            "uevent",
            "pwm1",
            "pwm1_enable",
            "temp1_label",
            "freq1_input",
            "fan0_input",
            "temp1025_input",
            "temp_input",
            "in0_fault",
        ] {
            assert!(parse(name).is_none(), "{name}");
        }
    }
}
