// SPDX-License-Identifier: GPL-3.0-or-later
//! Power sources: what `IOPowerSources` tells of batteries and UPS, and what the registry knows of the internal battery.

use std::io;

use objc2_core_foundation::CFType;
use objc2_io_kit as sys;

use super::cf::Table;
use super::iokit;

/// The most sources that are looked at.
const SOURCES_MAX: usize = 32;

/// One source, with the keys of `IOPSKeys.h`. `None` is what its description does not have.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Source {
    pub name: String,
    /// `InternalBattery`, `UPS`, or another type.
    pub kind: Option<String>,
    pub is_present: Option<bool>,
    /// In the units of `max_capacity`: percent for a battery of a Mac.
    pub current_capacity: Option<i64>,
    pub max_capacity: Option<i64>,
    /// In mV.
    pub voltage: Option<i64>,
    /// In mA. Always 0 for the internal battery: see [`battery`].
    pub current: Option<i64>,
    /// In degrees Celsius.
    pub temperature: Option<f64>,
    pub cycles: Option<i64>,
}

impl Source {
    /// `position` counts from 1, and names a source that has no name.
    fn of(description: &Table, position: usize) -> Self {
        let name = description.text("Name").filter(|name| !name.is_empty());
        Self {
            name: name.map_or_else(|| format!("PowerSource{position}"), str::to_owned),
            kind: description.text("Type").map(str::to_owned),
            is_present: description.boolean("Is Present"),
            current_capacity: description.integer("Current Capacity"),
            max_capacity: description.integer("Max Capacity"),
            voltage: description.integer("Voltage"),
            current: description.integer("Current"),
            temperature: description.real("Temperature"),
            cycles: description
                .integer("CycleCount")
                .or_else(|| description.integer("Cycle Count")),
        }
    }
}

/// The sources that there are now. None on a Mac without a battery and a UPS.
pub fn sources() -> io::Result<Vec<Source>> {
    let failed = |what: &str| io::Error::other(format!("{what} gives nothing"));
    let info =
        sys::IOPSCopyPowerSourcesInfo().ok_or_else(|| failed("IOPSCopyPowerSourcesInfo()"))?;
    // SAFETY: the blob is the one that the call before gave
    let list = unsafe { sys::IOPSCopyPowerSourcesList(Some(&info)) };
    let list = list.ok_or_else(|| failed("IOPSCopyPowerSourcesList()"))?;
    // SAFETY: what the list has in it are objects
    let list = unsafe { list.cast_unchecked::<CFType>() };
    let sources = list.iter().take(SOURCES_MAX).enumerate();
    Ok(sources
        .filter_map(|(at, source)| {
            // SAFETY: the blob, and a source of its list
            let found = unsafe { sys::IOPSGetPowerSourceDescription(Some(&info), Some(&source)) };
            Some(Source::of(&Table::of(&*found?)?, at + 1))
        })
        .collect())
}

/// What the driver of the internal battery tells.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Battery {
    /// In mV.
    pub voltage: Option<i64>,
    /// In mA, negative when the battery gives power.
    pub current: Option<i64>,
    pub cycles: Option<i64>,
}

/// `None` on a Mac without a battery.
pub fn battery() -> io::Result<Option<Battery>> {
    let found = iokit::services(c"AppleSmartBattery")?;
    Ok(found.first().map(|entry| {
        let number = |name| entry.property(name)?.integer();
        Battery {
            voltage: number("Voltage"),
            current: number("Amperage"),
            cycles: number("CycleCount"),
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::super::cf::Value;
    use super::*;

    #[test]
    fn a_description_is_read() {
        let text = |name: &str, value: &str| (name.to_owned(), Value::Text(value.into()));
        let number = |name: &str, value| (name.to_owned(), Value::Integer(value));
        let ups: Table = [
            text("Name", "Some UPS"),
            text("Type", "UPS"),
            ("Is Present".to_owned(), Value::Boolean(true)),
            number("Current Capacity", 80),
            number("Max Capacity", 100),
            number("Voltage", 27_000),
            number("Cycle Count", 7),
            ("Temperature".to_owned(), Value::Real(24.5)),
        ]
        .into_iter()
        .collect();
        let source = Source::of(&ups, 1);
        assert_eq!(source.name, "Some UPS");
        assert_eq!(source.kind.as_deref(), Some("UPS"));
        assert_eq!(source.voltage, Some(27_000));
        assert_eq!(source.temperature, Some(24.5));
        assert_eq!((source.cycles, source.current), (Some(7), None));
        assert_eq!(Source::of(&Table::default(), 3).name, "PowerSource3");
    }

    #[test]
    fn this_host_answers() {
        // a Mac without a battery has no source and no entry
        let internal = sources().unwrap();
        let internal = internal
            .iter()
            .any(|source| source.kind.as_deref() == Some("InternalBattery"));
        assert_eq!(battery().unwrap().is_some(), internal);
    }
}
