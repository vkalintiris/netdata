// SPDX-License-Identifier: GPL-3.0-or-later
//! Capacity and voltage of each battery.

use std::io;

use super::Env;
#[cfg(windows)]
use super::ModuleDef;
use crate::{ChartDef, Charts, Cx, Devices, Failure, Instance, Module, Table, Value, dim};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(super) const MODULE: ModuleDef = windows::MODULE;

/// What Windows says when it does not know a number.
const UNKNOWN: u32 = u32::MAX;

/// What the driver of a battery says.
#[derive(Clone, Copy, Debug)]
struct Battery {
    /// From 1; the charts are named after it, as in C.
    pub number: u32,
    pub full_charged_capacity: u32,
    /// Capacity and millivolts. None when the driver did not answer.
    pub status: Option<(u32, u32)>,
}

#[derive(Debug, PartialEq, Eq)]
struct Sample {
    /// Percent of what it holds when full.
    capacity: Option<i64>,
    millivolts: Option<i64>,
}

impl Battery {
    fn sample(&self) -> Sample {
        let (now, millivolts) = self.status.unwrap_or((UNKNOWN, UNKNOWN));
        let full = self.full_charged_capacity;
        let known = now != UNKNOWN && full != UNKNOWN && full != 0;
        Sample {
            capacity: known.then(|| (u64::from(now) * 100 / u64::from(full)).cast_signed()),
            millivolts: (millivolts != UNKNOWN).then(|| millivolts.into()),
        }
    }
}

static CHARTS: [ChartDef<Sample>; 2] = [
    ChartDef {
        type_id: "powersupply_capacity",
        id: "{}",
        context: "powersupply.capacity",
        family: "capacity",
        title: "Battery capacity",
        units: "percentage",
        priority: 9500,
        dims: &[dim("capacity").absolute(|s: &Sample| Value::or_gap(s.capacity))],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "powersupply_now",
        id: "{}",
        context: "powersupply.now",
        family: "now",
        title: "Power supply voltage",
        units: "v",
        priority: 9504,
        dims: &[dim("now")
            .scale(1, 1000)
            .absolute(|s: &Sample| Value::or_gap(s.millivolts))],
        ..ChartDef::LINE
    },
];

/// `list` gives the batteries that are there.
struct PowerSupply<F> {
    list: F,
    table: Table<Sample>,
    charts: Devices<u32, Charts<Sample>>,
}

impl<F: FnMut() -> io::Result<Vec<Battery>>> PowerSupply<F> {
    fn new(env: &Env, list: F) -> Self {
        Self {
            list,
            table: env.table(&CHARTS),
            charts: Devices::default(),
        }
    }
}

impl<F: FnMut() -> io::Result<Vec<Battery>>> Module for PowerSupply<F> {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let batteries = (self.list)()?;
        let table = &self.table;
        self.charts.scan(|charts| {
            for battery in &batteries {
                let new = || {
                    let name = format!("BAT{}", battery.number);
                    table.charts(Instance::new(name.as_str()).label("device", name.as_str()))
                };
                charts
                    .visit(&battery.number, new)
                    .update(cx, &battery.sample());
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests;
