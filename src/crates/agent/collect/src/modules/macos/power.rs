// SPDX-License-Identifier: GPL-3.0-or-later
//! Power sources: internal batteries and UPS. `IOPowerSources` says which there are and how full they are. For the internal
//! battery it has no voltage and no cycles, and a current that is always 0: those come from the registry.

use std::io;

use nd_sys::macos::power::{self, Battery, Source};
use nd_text::sanitize::fix_chart_name;

use super::macos_module;
use crate::{
    ChartDef, Charts, Cx, Device, Devices, Env, Failure, Instance, Module, ModuleDef, Start,
    Switch, Table, Value, dim,
};

pub(super) const MODULE: ModuleDef = ModuleDef {
    own_section: "plugin:macos:power_sources",
    ..macos_module(
        "power sources",
        "power",
        "power_sources",
        Start::Module(start),
    )
};

const INTERNAL: &str = "InternalBattery";

/// What is charted of one source.
#[derive(Clone, Copy, Debug, Default)]
struct Sample {
    /// Percent.
    capacity: Option<i64>,
    millivolts: Option<i64>,
    milliamperes: Option<i64>,
    cycles: Option<i64>,
    millicelsius: Option<i64>,
}

impl Sample {
    /// `battery` is what the registry says of the internal battery.
    fn new(source: &Source, battery: Option<Battery>) -> Self {
        let capacity = match (source.current_capacity, source.max_capacity) {
            (Some(now), Some(full)) if full > 0 => {
                let percent = now.saturating_mul(100).saturating_add(full / 2) / full;
                Some(percent.clamp(0, 100))
            }
            _ => None,
        };
        let registry = battery.unwrap_or_default();
        let is_internal = source.kind.as_deref() == Some(INTERNAL);
        Self {
            capacity,
            millivolts: registry
                .voltage
                .or(source.voltage)
                .filter(|volts| *volts > 0),
            // no chart is better than the constant 0 of an internal battery
            milliamperes: if is_internal {
                registry.current
            } else {
                source.current
            },
            cycles: registry
                .cycles
                .or(source.cycles)
                .filter(|cycles| *cycles >= 0),
            millicelsius: source
                .temperature
                .map(|celsius| (celsius * 1000.0).round() as i64),
        }
    }
}

const fn chart(
    type_id: &'static str,
    context: &'static str,
    family: &'static str,
    title: &'static str,
    units: &'static str,
    priority: i32,
) -> ChartDef<Sample> {
    ChartDef {
        type_id,
        id: "{}",
        context,
        family,
        title,
        units,
        priority,
        ..ChartDef::LINE
    }
}

static CHARTS: [ChartDef<Sample>; 4] = [
    ChartDef {
        switch: Switch::YesNo("battery capacity", true),
        dims: &[dim("capacity").absolute(|s: &Sample| Value::or_absent(s.capacity))],
        ..chart(
            "powersupply_capacity",
            "powersupply.capacity",
            "capacity",
            "Battery Capacity",
            "percentage",
            9500,
        )
    },
    ChartDef {
        switch: Switch::YesNo("power supply voltage", true),
        dims: &[dim("voltage")
            .scale(1, 1000)
            .absolute(|s: &Sample| Value::or_absent(s.millivolts))],
        ..chart(
            "powersupply_voltage",
            "powersupply.voltage",
            "voltage",
            "Power Supply Voltage",
            "V",
            9504,
        )
    },
    ChartDef {
        switch: Switch::YesNo("power supply current", true),
        dims: &[dim("current")
            .scale(1, 1000)
            .absolute(|s: &Sample| Value::or_absent(s.milliamperes))],
        ..chart(
            "powersupply_current",
            "powersupply.current",
            "current",
            "Power Supply Current",
            "A",
            9505,
        )
    },
    ChartDef {
        switch: Switch::YesNo("battery cycle count", true),
        dims: &[dim("cycles").absolute(|s: &Sample| Value::or_absent(s.cycles))],
        ..chart(
            "powersupply_cycles",
            "powersupply.cycles",
            "battery",
            "Battery Cycle Count",
            "cycles",
            9506,
        )
    },
];

/// It has labels of its own, as the sensors do.
static TEMPERATURE: [ChartDef<Sample>; 1] = [ChartDef {
    switch: Switch::YesNo("battery temperature", true),
    id: "macos_{}_battery_temperature",
    dims: &[dim("input")
        .scale(1, 1000)
        .absolute(|s: &Sample| Value::or_absent(s.millicelsius))],
    ..chart(
        "sensors",
        "system.hw.sensor.temperature.input",
        "Battery",
        "Battery Temperature",
        "degrees Celsius",
        70000,
    )
}];

/// The id of a new source: its name as an id, with a hash of the name when another source has that already.
fn unique_id(name: &str, taken: &[String]) -> String {
    let clean = String::from_utf8_lossy(&fix_chart_name(name)).into_owned();
    let is_free = |id: &String| !taken.contains(id);
    if is_free(&clean) {
        return clean;
    }
    // FNV-1a of 32 bits, as `simple_hash()` of C
    let hash = name.bytes().fold(0x811c_9dc5_u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    });
    let hashed = format!("{clean}_{hash:08x}");
    std::iter::once(hashed.clone())
        .chain((2..).map(|n| format!("{hashed}_{n}")))
        .find(is_free)
        .unwrap_or(hashed)
}

struct Supply {
    id: String,
    charts: Charts<Sample>,
    temperature: Charts<Sample>,
}

impl Device for Supply {
    fn gone(&mut self) {
        self.charts.obsolete();
        self.temperature.obsolete();
    }
}

/// What the module asks the system.
struct System {
    sources: Box<dyn FnMut() -> io::Result<Vec<Source>>>,
    battery: Box<dyn FnMut() -> Option<Battery>>,
}

struct PowerSources {
    system: System,
    table: Table<Sample>,
    temperature: Table<Sample>,
    /// By name, and by the count of sources with the same name before.
    supplies: Devices<(String, usize), Supply>,
    said_none: bool,
}

impl Module for PowerSources {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let Self {
            system,
            table,
            temperature,
            supplies,
            said_none,
        } = self;
        let mut sources = (system.sources)()?;
        sources.retain(|source| {
            let kind = source.kind.as_deref();
            source.is_present != Some(false) && matches!(kind, None | Some(INTERNAL | "UPS"))
        });
        if sources.is_empty() && !std::mem::replace(said_none, true) {
            tracing::info!("no battery and no UPS: no charts of power sources");
        }
        let mut taken: Vec<String> = supplies.iter().map(|(_, s)| s.id.clone()).collect();
        supplies.scan(|supplies| {
            for (at, source) in sources.iter().enumerate() {
                let before = sources.iter().take(at);
                let same = before.filter(|other| other.name == source.name).count();
                let supply = supplies.visit(&(source.name.clone(), same), || {
                    let id = unique_id(&source.name, &taken);
                    taken.push(id.clone());
                    let instance = Instance::new(id.as_str())
                        .label("device", id.as_str())
                        .label("source", "iokit");
                    let sensor = instance
                        .clone()
                        .label("driver", "IOPowerSources")
                        .label("subsystem", "battery")
                        .label("chip_id", id.as_str())
                        .label("feature", "battery_temperature")
                        .label("label", "Battery Temperature")
                        .label("path", format!("IOPowerSources/{id}"))
                        .label("sensor", "battery_temperature");
                    Supply {
                        charts: table.charts(instance),
                        temperature: temperature.charts(sensor),
                        id,
                    }
                });
                let is_internal = source.kind.as_deref() == Some(INTERNAL);
                let battery = is_internal.then(|| (system.battery)()).flatten();
                let sample = Sample::new(source, battery);
                supply.charts.update(cx, &sample);
                supply.temperature.update(cx, &sample);
            }
            Ok(())
        })
    }
}

fn module(env: &Env, system: System) -> Result<Box<dyn Module>, Failure> {
    let table = env.table(&CHARTS);
    let temperature = env.table(&TEMPERATURE);
    if table.is_all_off() && temperature.is_all_off() {
        return Err(Failure::disable("all charts are switched off"));
    }
    Ok(Box::new(PowerSources {
        system,
        table,
        temperature,
        supplies: Devices::default(),
        said_none: false,
    }))
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    module(
        env,
        System {
            sources: Box::new(power::sources),
            // without an answer the values of the registry have a gap
            battery: Box::new(|| power::battery().ok().flatten()),
        },
    )
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use super::*;
    use crate::Rig;

    fn ups(name: &str) -> Source {
        Source {
            name: name.into(),
            kind: Some("UPS".into()),
            is_present: Some(true),
            current_capacity: Some(1999),
            max_capacity: Some(2000),
            voltage: Some(27_100),
            current: Some(-1500),
            temperature: Some(24.5),
            ..Source::default()
        }
    }

    fn internal() -> Source {
        Source {
            name: "InternalBattery-0".into(),
            kind: Some(INTERNAL.into()),
            current_capacity: Some(80),
            max_capacity: Some(100),
            current: Some(0),
            ..Source::default()
        }
    }

    fn rig(there: &Rc<RefCell<Vec<Source>>>, battery: Option<Battery>) -> Rig {
        let host = tempfile::tempdir().unwrap();
        let answer = there.clone();
        Rig::start_with(&MODULE, host.path(), [], |env| {
            module(
                env,
                System {
                    sources: Box::new(move || Ok(answer.borrow().clone())),
                    battery: Box::new(move || battery),
                },
            )
        })
        .unwrap()
    }

    #[test]
    fn a_ups_comes_and_goes() {
        let there = Rc::new(RefCell::new(Vec::new()));
        let mut rig = rig(&there, None);
        // no source at all
        rig.collect().unwrap();
        assert_eq!(rig.recorder.charts().iter().count(), 0);

        let absent = Source {
            is_present: Some(false),
            ..ups("absent")
        };
        there
            .borrow_mut()
            .extend([ups("Back UPS"), ups("Back UPS"), absent]);
        rig.after(1).unwrap();
        let charts = rig.recorder.charts();
        let value = |id: &str, dimension| charts.get(id).and_then(|c| c.value(dimension));
        let id = "powersupply_capacity.Back_UPS";
        assert_eq!(value(id, "capacity"), Some(100));
        assert_eq!(charts.get(id).unwrap().label("source"), Some("iokit"));
        assert_eq!(
            value("powersupply_voltage.Back_UPS", "voltage"),
            Some(27_100)
        );
        assert_eq!(
            value("powersupply_current.Back_UPS", "current"),
            Some(-1500)
        );
        let sensor = "sensors.macos_Back_UPS_battery_temperature";
        assert_eq!(value(sensor, "input"), Some(24_500));
        assert!(charts.get("powersupply_cycles.Back_UPS").is_none());
        // two of one name are two
        let twins = charts.iter();
        let twins = twins.filter(|(id, _)| id.starts_with("powersupply_capacity.Back_UPS_"));
        assert_eq!(twins.count(), 1);
        assert!(charts.get("powersupply_capacity.absent").is_none());

        there.borrow_mut().clear();
        rig.after(1).unwrap();
        assert!(rig.recorder.charts().iter().all(|(_, c)| c.obsolete));
    }

    #[test]
    fn the_internal_battery_has_the_values_of_the_registry() {
        let there = Rc::new(RefCell::new(vec![internal()]));
        let registry = Battery {
            voltage: Some(12_212),
            current: Some(-1036),
            cycles: Some(196),
        };
        let mut with = rig(&there, Some(registry));
        with.collect().unwrap();
        let charts = with.recorder.charts();
        let value = |id: &str, dimension| charts.get(id).and_then(|c| c.value(dimension));
        assert_eq!(
            value("powersupply_current.InternalBattery-0", "current"),
            Some(-1036)
        );
        assert_eq!(
            value("powersupply_cycles.InternalBattery-0", "cycles"),
            Some(196)
        );

        let mut without = rig(&there, None);
        without.collect().unwrap();
        let charts = without.recorder.charts();
        assert!(
            charts
                .get("powersupply_current.InternalBattery-0")
                .is_none()
        );
        assert!(
            charts
                .get("powersupply_capacity.InternalBattery-0")
                .is_some()
        );
    }

    #[test]
    fn the_power_sources_of_this_host_can_be_read() {
        let host = tempfile::tempdir().unwrap();
        let mut rig = Rig::start(&MODULE, host.path(), []).unwrap();
        rig.collect().unwrap();
    }
}
