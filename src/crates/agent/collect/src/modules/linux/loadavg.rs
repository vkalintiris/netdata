// SPDX-License-Identifier: GPL-3.0-or-later
//! `/proc/loadavg`.

use super::proc_module;
use crate::{
    Charts, Cx, Env, Failure, Instance, KeptFile, Module, ModuleDef, Separators, Start,
    common::{ACTIVE_PROCESSES, ActiveProcesses, LOAD, Load},
    decimal, number, read_once,
};

pub(super) const MODULE: ModuleDef = proc_module("/proc/loadavg", "loadavg", Start::Module(start));

struct LoadAverage {
    file: KeptFile,
    pid_max: Option<u64>,
    load: Charts<Load>,
    active: Charts<ActiveProcesses>,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let path = env.path("filename to monitor", "/proc/loadavg");
    let pid_max = read_once(&env.host_path("/proc/sys/kernel/pid_max"));
    Ok(Box::new(LoadAverage {
        file: KeptFile::open(path)?,
        pid_max: pid_max.ok().map(|text| number(&text)),
        load: env.table(&LOAD).charts(Instance::default()),
        active: env.table(&ACTIVE_PROCESSES).charts(Instance::default()),
    }))
}

impl Module for LoadAverage {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        const WORDS: Separators = Separators::new(",:|/");
        let text = self.file.read()?;
        let [one, five, fifteen, _running, active, _last_pid] = WORDS
            .first(text)
            .ok_or_else(|| Failure::disable("loadavg has less than 6 words"))?;
        let averages = [one, five, fifteen].map(decimal);
        let processes = ActiveProcesses {
            active: number(active),
            pid_max: self.pid_max,
        };
        self.load.update(cx, &averages);
        self.active.update(cx, &processes);
        Ok(())
    }
}
