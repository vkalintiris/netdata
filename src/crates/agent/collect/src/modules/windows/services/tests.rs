// SPDX-License-Identifier: GPL-3.0-or-later
use std::{cell::RefCell, rc::Rc};

use super::*;
use crate::modules::windows::{Rig, tests};

type List = Rc<RefCell<io::Result<Vec<(String, State)>>>>;

fn rig() -> (Rig, List) {
    let list: List = Rc::new(RefCell::new(Ok(Vec::new())));
    let seen = list.clone();
    let rig = tests::rig("PerflibServices", [], |env| {
        Ok(Box::new(Services::new(env, move || {
            match &*seen.borrow() {
                Ok(services) => Ok(services.clone()),
                Err(error) => Err(error.kind().into()),
            }
        })))
    });
    (rig, list)
}

fn services(list: &[(&str, State)]) -> io::Result<Vec<(String, State)>> {
    Ok(list.iter().map(|(n, s)| ((*n).into(), *s)).collect())
}

#[test]
fn each_service_has_a_chart_with_one_state_set() {
    let (mut rig, list) = rig();
    *list.borrow_mut() = services(&[("W32Time", State::Running), ("A b", State::Paused)]);
    rig.collect().unwrap();

    let chart = rig.recorder.chart("service.service_W32Time_state").unwrap();
    assert_eq!(chart.context, "windows.service_state");
    assert_eq!((chart.priority, chart.units.as_str()), (21085, "state"));
    assert_eq!(chart.labels[0].value, "W32Time");
    let ids: Vec<_> = chart.dimensions.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "running",
            "stopped",
            "start_pending",
            "stop_pending",
            "continue_pending",
            "pause_pending",
            "paused",
            "unknown"
        ]
    );
    let set: Vec<_> = chart.dimensions.iter().map(|d| d.value).collect();
    assert_eq!(set.iter().filter(|v| **v == Some(1)).count(), 1);
    assert_eq!(chart.value("running"), Some(1));
    // an id cannot have a blank, the label keeps the name
    let paused = rig.recorder.chart("service.service_A_b_state").unwrap();
    assert_eq!(paused.value("paused"), Some(1));
    assert_eq!(paused.labels[0].value, "A b");
}

#[test]
fn services_come_and_go_and_a_failed_list_ends_none() {
    let (mut rig, list) = rig();
    *list.borrow_mut() = services(&[("a", State::Running), ("b", State::Stopped)]);
    rig.collect().unwrap();

    *list.borrow_mut() = Err(io::ErrorKind::PermissionDenied.into());
    assert!(matches!(rig.after(30), Err(Failure::Skip(_))));
    assert_eq!(rig.recorder.live().len(), 2);

    *list.borrow_mut() = services(&[("a", State::StopPending), ("c", State::Running)]);
    rig.after(30).unwrap();
    assert_eq!(
        rig.recorder.live(),
        ["service.service_a_state", "service.service_c_state"]
    );
}
