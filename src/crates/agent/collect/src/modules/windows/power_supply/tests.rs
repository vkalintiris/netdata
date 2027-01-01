// SPDX-License-Identifier: GPL-3.0-or-later
use std::{cell::RefCell, rc::Rc};

use super::*;
use crate::modules::windows::tests;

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
    let mut rig = tests::rig("GetPowerSupply", [], |env| {
        Ok(Box::new(PowerSupply::new(env, move || {
            Ok(seen.borrow().clone())
        })))
    });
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
