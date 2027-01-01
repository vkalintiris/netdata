// SPDX-License-Identifier: GPL-3.0-or-later
//! The temperature of the thermal zones, which the firmware of some machines has.

use nd_collect_framework::perf::{Object, Query, Reader};
use nd_text::sanitize::fix_chart_name;

use super::{Collector, Env, ModuleDef, windows_module};
use crate::{ChartDef, Cx, Devices, DynChart, DynTable, Failure, Instance, Module, Value, dyn_dim};

pub(super) const MODULE: ModuleDef = ModuleDef {
    enabled: false,
    ..windows_module::<ThermalZones>("PerflibThermalZone")
};

static OBJECT: Object = Object {
    name: "Thermal Zone Information",
    // in kelvin
    counters: &["Temperature"],
};

static CHART: ChartDef<()> = ChartDef {
    type_id: "system",
    id: "thermalzone_{}_temperature",
    context: "system.thermalzone_temperature",
    family: "thermalzone",
    title: "Thermal zone temperature",
    units: "Celsius",
    priority: 8002,
    ..ChartDef::LINE
};

/// The chart of a zone, and the id of its dimension, which is that of the chart.
struct Zone {
    dimension: String,
    chart: DynChart,
}

impl crate::Device for Zone {
    fn gone(&mut self) {
        self.chart.obsolete();
    }
}

struct ThermalZones {
    query: Query,
    reader: Reader,
    table: DynTable,
    zones: Devices<String, Zone>,
}

impl Collector for ThermalZones {
    const EVERY: u32 = 5;

    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        Ok(Box::new(Self {
            query: env.shared().perflib.query(&[&OBJECT]),
            reader: Reader::new(&OBJECT),
            table: env.dynamic(&CHART),
            zones: Devices::default(),
        }))
    }
}

impl Module for ThermalZones {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let Self {
            query,
            reader,
            table,
            zones,
        } = self;
        let snapshot = query.read(cx.tick.uptime)?;
        // without the object the charts stay and get a gap
        let Some(rows) = reader.read(&snapshot)? else {
            return Ok(());
        };
        zones.scan(|zones| {
            for row in rows {
                let zone = zones.visit(row.name(), || {
                    let id = format!("thermalzone_{}_temperature", row.name());
                    let instance = Instance::new(row.name()).sanitized();
                    Zone {
                        dimension: String::from_utf8_lossy(&fix_chart_name(id)).into_owned(),
                        chart: table.chart(instance.label("thermalzone", row.name())),
                    }
                });
                // a chart that is not updated has a gap
                let Some(kelvin) = row.sample("Temperature") else {
                    continue;
                };
                let celsius = Value::scaled(kelvin.value as f64 - 273.15, 1.0);
                let dimension = dyn_dim(&zone.dimension).named("temperature");
                zone.chart.update(cx, [dimension.absolute(celsius)]);
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use nd_collect_framework::perf::FakeObject;

    use super::*;
    use crate::modules::windows::Rig;

    #[test]
    fn zones_are_charted_in_celsius_while_they_are_there() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        let machine = rig.setup.shared.machine.clone();
        let object = |zones: &[(&str, u64)]| {
            let object = FakeObject::new("Thermal Zone Information").counters(OBJECT.counters);
            zones.iter().fold(object, |object, (zone, kelvin)| {
                object.instance(zone, &[*kelvin])
            })
        };
        machine.set([object(&[(r"\_TZ.TZ00", 300)])]);
        rig.collect().unwrap();

        let id = String::from_utf8(fix_chart_name(r"thermalzone_\_TZ.TZ00_temperature")).unwrap();
        let zone = rig.recorder.chart(&format!("system.{id}")).unwrap();
        assert_eq!(
            (&*zone.context, zone.priority),
            ("system.thermalzone_temperature", 8002)
        );
        // the daemon writes `\` in labels as `/`
        assert_eq!(zone.label("thermalzone"), Some("/_TZ.TZ00"));
        let [dimension] = &zone.dimensions[..] else {
            panic!("{:?}", zone.dimensions);
        };
        assert_eq!((&dimension.id, &*dimension.name), (&id, "temperature"));
        assert_eq!(dimension.value, Some(26));

        machine.set([object(&[])]);
        rig.after(5).unwrap();
        assert!(rig.recorder.live().is_empty());
    }

    #[test]
    fn a_zone_without_its_counter_has_no_chart() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        let object = FakeObject::new("Thermal Zone Information").instance("TZ", &[]);
        rig.setup.shared.machine.set([object]);
        rig.collect().unwrap();
        assert!(rig.recorder.live().is_empty());
    }
}
