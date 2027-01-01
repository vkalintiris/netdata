// SPDX-License-Identifier: GPL-3.0-or-later
//! The state of each service: one chart a service, with a dimension for each state.

use std::io;

use super::Env;
#[cfg(windows)]
use super::ModuleDef;
use crate::{ChartDef, Charts, Cx, Devices, Failure, Instance, Module, Table, dim};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(super) const MODULE: ModuleDef = windows::MODULE;

/// As `SERVICE_STATUS.dwCurrentState` of Windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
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
struct Services<F> {
    list: F,
    table: Table<State>,
    charts: Devices<String, Charts<State>>,
}

impl<F: FnMut() -> io::Result<Vec<(String, State)>>> Services<F> {
    fn new(env: &Env, list: F) -> Self {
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
mod tests;
