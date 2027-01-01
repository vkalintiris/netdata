// SPDX-License-Identifier: GPL-3.0-or-later
//! The sessions of users: with a connection, and without one.

use nd_collect_framework::perf::{Object, Row};

use super::{Collector, Env, ModuleDef, OneRow, windows_module};
use crate::{ChartDef, Charts, Cx, Failure, Instance, Module, dim};

pub(super) const MODULE: ModuleDef = windows_module::<Sessions>("PerflibTerminalServices");

static OBJECT: Object = Object {
    name: "Terminal Services",
    counters: &["Active Sessions", "Inactive Sessions"],
};

static CHARTS: [ChartDef<Row>; 1] = [ChartDef {
    type_id: "terminal_services",
    id: "sessions",
    family: "sessions",
    title: "Terminal Services sessions",
    units: "sessions",
    priority: 21332,
    dims: &[
        dim("active").absolute(|s: &Row| s.raw("Active Sessions")),
        dim("inactive").absolute(|s: &Row| s.raw("Inactive Sessions")),
    ],
    ..ChartDef::STACKED
}];

struct Sessions {
    sessions: OneRow,
    charts: Charts<Row>,
}

impl Collector for Sessions {
    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        Ok(Box::new(Self {
            sessions: OneRow::new(env, &OBJECT),
            charts: env.table(&CHARTS).charts(Instance::default()),
        }))
    }
}

impl Module for Sessions {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        // without the object the chart stays and gets a gap
        if let Some(sessions) = self.sessions.read(cx)? {
            self.charts.update(cx, sessions);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use nd_collect_framework::perf::FakeObject;

    use super::*;
    use crate::modules::windows::Rig;

    #[test]
    fn sessions_are_counted() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        let object = FakeObject::new("Terminal Services").counters(OBJECT.counters);
        rig.setup.shared.machine.set([object.row(&[2, 1])]);
        rig.collect().unwrap();

        let chart = rig.recorder.chart("terminal_services.sessions").unwrap();
        assert_eq!(chart.priority, 21332);
        assert_eq!(
            (chart.value("active"), chart.value("inactive")),
            (Some(2), Some(1))
        );
    }
}
