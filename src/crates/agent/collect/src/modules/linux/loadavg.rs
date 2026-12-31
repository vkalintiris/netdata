// SPDX-License-Identifier: GPL-3.0-or-later
//! `/proc/loadavg`.

use super::proc_module;
use crate::{
    ChartDef, Charts, Cx, Env, Failure, Instance, KeptFile, Module, ModuleDef, Separators, Start,
    Switch, Value, Var, decimal, dim, number, read_once,
};

pub(super) const MODULE: ModuleDef = proc_module("/proc/loadavg", "loadavg", Start::Module(start));

struct Load {
    averages: [f64; 3],
    active: u64,
    pid_max: Option<u64>,
}

static CHARTS: [ChartDef<Load>; 2] = [
    ChartDef {
        type_id: "system",
        id: "load",
        family: "load",
        title: "System Load Average",
        units: "load",
        priority: 100,
        // the kernel calculates it every 5 seconds
        min_every: 5,
        switch: Switch::YesNo("enable load average", true),
        dims: &[
            dim("load1")
                .scale(1, 1000)
                .absolute(|l| Value::scaled(l.averages[0], 1000.0)),
            dim("load5")
                .scale(1, 1000)
                .absolute(|l| Value::scaled(l.averages[1], 1000.0)),
            dim("load15")
                .scale(1, 1000)
                .absolute(|l| Value::scaled(l.averages[2], 1000.0)),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "system",
        id: "active_processes",
        family: "processes",
        title: "System Active Processes",
        units: "processes",
        priority: 750,
        switch: Switch::YesNo("enable total processes", true),
        dims: &[dim("active").absolute(|l| l.active.into())],
        vars: &[Var {
            name: "pidmax",
            get: |l| l.pid_max.map(|max| max as f64),
        }],
        ..ChartDef::LINE
    },
];

struct LoadAverage {
    file: KeptFile,
    pid_max: Option<u64>,
    charts: Charts<Load>,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let path = env.path("filename to monitor", "/proc/loadavg");
    let pid_max = read_once(&env.host_path("/proc/sys/kernel/pid_max"));
    Ok(Box::new(LoadAverage {
        file: KeptFile::open(path)?,
        pid_max: pid_max.ok().map(|text| number(&text)),
        charts: env.table(&CHARTS).charts(Instance::default()),
    }))
}

impl Module for LoadAverage {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        const WORDS: Separators = Separators::new(",:|/");
        let text = self.file.read()?;
        let [one, five, fifteen, _running, active, _last_pid] = WORDS
            .first(text)
            .ok_or_else(|| Failure::disable("loadavg has less than 6 words"))?;
        let load = Load {
            averages: [one, five, fifteen].map(decimal),
            active: number(active),
            pid_max: self.pid_max,
        };
        self.charts.update(cx, &load);
        Ok(())
    }
}
