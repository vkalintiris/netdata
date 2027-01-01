// SPDX-License-Identifier: GPL-3.0-or-later
//! The state of each service: one chart a service, with a dimension for each state.

use std::io;

use super::{Collector, Env, ModuleDef, windows_module};
use crate::{ChartDef, Charts, Cx, Devices, Failure, Instance, Module, Table, dim};

/// As `SERVICE_STATUS.dwCurrentState` of Windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum State {
    Stopped,
    StartPending,
    StopPending,
    Running,
    ContinuePending,
    PausePending,
    Paused,
    /// None of those that Windows has today.
    Unknown,
}

/// The entry of the module, with `C` to start it: the list of the services comes from Windows.
pub(super) const fn entry<C: Collector>() -> ModuleDef {
    ModuleDef {
        // the charts of C say it without the last letter
        module: "PerflibService",
        // the list is long and changes seldom
        thread: "P[services]",
        ..windows_module::<C>("PerflibServices")
    }
}

static CHARTS: [ChartDef<State>; 1] = [ChartDef {
    type_id: "service",
    id: "service_{}_state",
    context: "windows.service_state",
    family: "service",
    title: "Service state",
    units: "state",
    priority: 21085,
    dims: &[
        dim("running").absolute(|s: &State| (*s == State::Running).into()),
        dim("stopped").absolute(|s: &State| (*s == State::Stopped).into()),
        dim("start_pending").absolute(|s: &State| (*s == State::StartPending).into()),
        dim("stop_pending").absolute(|s: &State| (*s == State::StopPending).into()),
        dim("continue_pending").absolute(|s: &State| (*s == State::ContinuePending).into()),
        dim("pause_pending").absolute(|s: &State| (*s == State::PausePending).into()),
        dim("paused").absolute(|s: &State| (*s == State::Paused).into()),
        dim("unknown").absolute(|s: &State| (*s == State::Unknown).into()),
    ],
    ..ChartDef::LINE
}];

/// `list` gives the name and the state of each service.
pub(super) struct Services<F> {
    list: F,
    table: Table<State>,
    charts: Devices<String, Charts<State>>,
}

impl<F: FnMut() -> io::Result<Vec<(String, State)>>> Services<F> {
    pub(super) fn new(env: &Env, list: F) -> Self {
        Self {
            list,
            table: env.table(&CHARTS),
            charts: Devices::default(),
        }
    }
}

impl<F: FnMut() -> io::Result<Vec<(String, State)>>> Module for Services<F> {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let services = (self.list)()?;
        let table = &self.table;
        self.charts.scan(|charts| {
            for (name, state) in services.iter().filter(|(name, _)| !name.is_empty()) {
                let new = || table.charts(Instance::new(name).sanitized().label("service", name));
                charts.visit(name.as_str(), new).update(cx, state);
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
        const EVERY: u32 = 30;
        fn start(_: &Env) -> Result<Box<dyn Module>, Failure> {
            Err(Failure::disable("only in a test"))
        }
    }

    type List = Rc<RefCell<io::Result<Vec<(String, State)>>>>;

    fn rig() -> (Rig, List) {
        let list: List = Rc::new(RefCell::new(Ok(Vec::new())));
        let seen = list.clone();
        let rig = Rig::start_with(&entry::<NoMachine>(), Path::new(""), [], |env| {
            Ok(Box::new(Services::new(env, move || {
                match &*seen.borrow() {
                    Ok(services) => Ok(services.clone()),
                    Err(error) => Err(error.kind().into()),
                }
            })))
        });
        (rig.unwrap(), list)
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
        assert_eq!(chart.module, "PerflibService");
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
}
