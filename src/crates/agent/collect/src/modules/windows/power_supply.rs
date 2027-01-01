// SPDX-License-Identifier: GPL-3.0-or-later
//! Capacity and voltage of each battery.

use std::io;

use super::{Collector, Env, ModuleDef, windows_module};
use crate::{ChartDef, Charts, Cx, Devices, Failure, Instance, Module, Table, Value, dim};

/// What Windows says when it does not know a number.
const UNKNOWN: u32 = u32::MAX;

/// What the driver of a battery says.
#[derive(Clone, Copy, Debug)]
pub(super) struct Battery {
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

/// The entry of the module, with `C` to start it: the batteries come from Windows.
pub(super) const fn entry<C: Collector>() -> ModuleDef {
    windows_module::<C>("GetPowerSupply")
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
pub(super) struct PowerSupply<F> {
    list: F,
    table: Table<Sample>,
    charts: Devices<u32, Charts<Sample>>,
}

impl<F: FnMut() -> io::Result<Vec<Battery>>> PowerSupply<F> {
    pub(super) fn new(env: &Env, list: F) -> Self {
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
mod tests {
    use std::{cell::RefCell, path::Path, rc::Rc};

    use super::*;
    use crate::modules::windows::Rig;

    struct NoMachine;

    impl Collector for NoMachine {
        fn start(_: &Env) -> Result<Box<dyn Module>, Failure> {
            Err(Failure::disable("only in a test"))
        }
    }

    const fn battery(number: u32, full: u32, status: Option<(u32, u32)>) -> Battery {
        Battery {
            number,
            full_charged_capacity: full,
            status,
        }
    }

    #[test]
    fn what_is_unknown_is_no_number() {
        let sample = |capacity, millivolts| Sample {
            capacity,
            millivolts,
        };
        for (full, status, expected) in [
            (
                50_000,
                Some((25_000, 12_600)),
                sample(Some(50), Some(12_600)),
            ),
            (3, Some((2, 0)), sample(Some(66), Some(0))),
            (100, Some((UNKNOWN, 1)), sample(None, Some(1))),
            (100, Some((1, UNKNOWN)), sample(Some(1), None)),
            (0, Some((1, 1)), sample(None, Some(1))),
            (UNKNOWN, Some((1, 1)), sample(None, Some(1))),
            (100, None, sample(None, None)),
        ] {
            assert_eq!(
                battery(1, full, status).sample(),
                expected,
                "{full} {status:?}"
            );
        }
    }

    #[test]
    fn charts_of_batteries_that_come_and_go() {
        let list = Rc::new(RefCell::new(vec![battery(1, 100, Some((40, 12_000)))]));
        let seen = list.clone();
        let mut rig = Rig::start_with(&entry::<NoMachine>(), Path::new(""), [], |env| {
            Ok(Box::new(PowerSupply::new(env, move || {
                Ok(seen.borrow().clone())
            })))
        })
        .unwrap();
        rig.collect().unwrap();

        let capacity = rig.recorder.chart("powersupply_capacity.BAT1").unwrap();
        assert_eq!(capacity.context, "powersupply.capacity");
        assert_eq!(capacity.module, "GetPowerSupply");
        assert_eq!(capacity.labels[0].value, "BAT1");
        assert_eq!(capacity.value("capacity"), Some(40));
        let voltage = rig.recorder.chart("powersupply_now.BAT1").unwrap();
        assert_eq!(voltage.context, "powersupply.now");
        assert_eq!(voltage.dimensions[0].divisor, 1000);
        assert_eq!(voltage.value("now"), Some(12_000));

        // a driver that does not answer is a gap; a second battery that never does has no charts
        *list.borrow_mut() = vec![battery(1, 100, None), battery(2, 100, None)];
        rig.after(1).unwrap();
        assert_eq!(
            rig.recorder.live(),
            ["powersupply_capacity.BAT1", "powersupply_now.BAT1"]
        );
        let capacity = rig.recorder.chart("powersupply_capacity.BAT1").unwrap();
        assert_eq!(capacity.updates, 1);

        list.borrow_mut().clear();
        rig.after(1).unwrap();
        assert!(rig.recorder.live().is_empty());
    }
}
