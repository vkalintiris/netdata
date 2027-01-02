// SPDX-License-Identifier: GPL-3.0-or-later
//! Batteries that ACPI knows. The kernel adds them up: there is one capacity for all.

use std::io;

use nd_sys::freebsd::sysctl;

use super::freebsd_module;
use crate::{
    ChartDef, Charts, Cx, Env, Failure, Instance, Module, ModuleDef, Start, Value,
    common::power_supply, dim,
};

pub(super) const MODULE: ModuleDef =
    freebsd_module("hw.acpi.battery", "acpi_battery", Start::Module(start));

const NAME: &str = "acpi_battery";

static CAPACITY: [ChartDef<Option<i64>>; 1] = [{
    let chart = power_supply(
        "capacity",
        "powersupply_capacity",
        "powersupply.capacity",
        "Battery Capacity",
        "percentage",
        9500,
        &[],
    );
    ChartDef {
        type_id: chart.type_id,
        id: chart.id,
        context: chart.context,
        family: chart.family,
        title: chart.title,
        units: chart.units,
        priority: chart.priority,
        dims: &[dim("capacity").absolute(|percent: &Option<i64>| Value::or_gap(*percent))],
        ..ChartDef::LINE
    }
}];

/// What the two values of the kernel mean.
#[derive(Debug, PartialEq, Eq)]
enum Battery {
    /// No battery is there.
    Gone,
    /// There is one, and its capacity is this, or unknown now.
    There(Option<i64>),
}

/// `life` is -1 when no battery has valid data.
fn battery(units: i32, life: i32) -> Battery {
    if units <= 0 {
        Battery::Gone
    } else {
        Battery::There((life >= 0).then_some(life.into()))
    }
}

/// The values are not there when no battery driver is attached.
fn read() -> io::Result<Battery> {
    let units = sysctl::structure(c"hw.acpi.battery.units")?;
    let life = sysctl::structure(c"hw.acpi.battery.life")?;
    Ok(battery(units, life))
}

struct Acpi {
    charts: Charts<Option<i64>>,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    read().map_err(Failure::disable)?;
    Ok(Box::new(Acpi {
        charts: env
            .table(&CAPACITY)
            .charts(Instance::new(NAME).label("device", NAME)),
    }))
}

impl Module for Acpi {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let battery = match read() {
            Ok(battery) => battery,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Battery::Gone,
            Err(error) => return Err(error.into()),
        };
        match battery {
            Battery::Gone => self.charts.obsolete(),
            Battery::There(percent) => self.charts.update(cx, &percent),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_battery_is_there_with_its_charge_or_gone() {
        assert_eq!(battery(0, -1), Battery::Gone);
        assert_eq!(battery(0, 50), Battery::Gone);
        assert_eq!(battery(2, -1), Battery::There(None));
        assert_eq!(battery(1, 0), Battery::There(Some(0)));
        assert_eq!(battery(1, 97), Battery::There(Some(97)));
    }
}
