// SPDX-License-Identifier: GPL-3.0-or-later
//! How much the system slows down because it is hot. Its names are those of `powermetrics`, which needs root and shows the
//! same.

use nd_sys::macos::{
    sysctl,
    thermal::{Pressure, ThermalPressure},
};

use super::macos_module;
use crate::{ChartDef, Charts, Cx, Env, Failure, Instance, Module, ModuleDef, Start, Switch, dim};

pub(super) const MODULE: ModuleDef = ModuleDef {
    // it asks a service of the system
    thread: "P[macos thermal]",
    ..macos_module(
        "powermetrics",
        "pwrmet",
        "powermetrics",
        Start::Module(start),
    )
};

const TITLE: &str = "Thermal Pressure State";

static CHARTS: [ChartDef<Pressure>; 1] = [ChartDef {
    type_id: "sensors",
    id: "macos_thermal_pressure_state",
    context: "system.hw.sensor.state.input",
    family: "State",
    title: TITLE,
    units: "status",
    priority: 69990,
    switch: Switch::YesNo("thermal pressure", true),
    dims: &[
        dim("nominal").absolute(|now| (*now == Pressure::Nominal).into()),
        dim("moderate").absolute(|now| (*now == Pressure::Moderate).into()),
        dim("heavy").absolute(|now| (*now == Pressure::Heavy).into()),
        dim("sleeping").absolute(|now| (*now == Pressure::Sleeping).into()),
        dim("trapping").absolute(|now| (*now == Pressure::Trapping).into()),
        dim("undefined").absolute(|now| (*now == Pressure::Unknown).into()),
    ],
    ..ChartDef::LINE
}];

struct Thermal {
    source: ThermalPressure,
    every: u32,
    charts: Charts<Pressure>,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let table = env.table(&CHARTS);
    let every = env.options().milliseconds("sample every", 1000);
    if table.is_all_off() {
        return Err(Failure::disable("its chart is switched off"));
    }
    if sysctl::number(c"kern.hv_vmm_present").is_some_and(|is_virtual| is_virtual != 0) {
        return Err(Failure::disable(
            "a virtual machine does not know how hot the Mac is",
        ));
    }
    let source = ThermalPressure::open()?;
    let of_powermetrics = ["source", "driver", "chip_id", "device"];
    let instance = of_powermetrics
        .into_iter()
        .fold(Instance::default(), |instance, name| {
            instance.label(name, "powermetrics")
        })
        .label("subsystem", "thermal")
        .label("feature", "thermal_pressure")
        .label("sensor", "thermal_pressure")
        .label("label", TITLE)
        .label("path", "powermetrics/thermal_pressure");
    Ok(Box::new(Thermal {
        source,
        every: u32::try_from(every.clamp(1000, 60_000))
            .unwrap_or(1000)
            .div_ceil(1000),
        charts: table.charts(instance),
    }))
}

impl Module for Thermal {
    fn every(&self) -> u32 {
        self.every
    }
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        self.charts.update(cx, &self.source.now()?);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::Rig;

    const SECTION: &str = "plugin:macos:powermetrics";

    #[test]
    fn one_state_is_set_and_a_virtual_machine_is_refused() {
        let options = [(SECTION, "sample every", "1500")];
        let mut rig = match Rig::start(&MODULE, Path::new(""), options) {
            Ok(rig) => rig,
            Err(why) => {
                assert!(why.to_string().contains("virtual machine"));
                return;
            }
        };
        rig.collect().unwrap();
        let chart = rig
            .recorder
            .chart("sensors.macos_thermal_pressure_state")
            .unwrap();
        let sum: i64 = chart.dimensions.iter().filter_map(|d| d.value).sum();
        assert_eq!((chart.dimensions.len(), sum), (6, 1));
        assert_eq!(chart.label("path"), Some("powermetrics/thermal_pressure"));
    }

    #[test]
    fn it_can_be_switched_off() {
        let options = [(SECTION, "thermal pressure", "no")];
        assert!(Rig::start(&MODULE, Path::new(""), options).is_err());
    }
}
