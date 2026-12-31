// SPDX-License-Identifier: GPL-3.0-or-later
//! `/proc/sys/kernel/random/entropy_avail`.

use super::proc_module;
use crate::{
    ChartDef, Charts, Cx, Env, Failure, Instance, KeptFile, Module, ModuleDef, Start, dim, number,
};

pub(super) const MODULE: ModuleDef = proc_module(
    "/proc/sys/kernel/random/entropy_avail",
    "entropy",
    Start::Module(start),
);

static CHARTS: [ChartDef<u64>; 1] = [ChartDef {
    type_id: "system",
    id: "entropy",
    family: "entropy",
    title: "Available Entropy",
    units: "entropy",
    priority: 1000,
    dims: &[dim("entropy").absolute(|e| (*e).into())],
    ..ChartDef::LINE
}];

struct Entropy {
    file: KeptFile,
    charts: Charts<u64>,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let path = env.path(
        "filename to monitor",
        "/proc/sys/kernel/random/entropy_avail",
    );
    Ok(Box::new(Entropy {
        file: KeptFile::open(path)?,
        charts: env.table(&CHARTS).charts(Instance::default()),
    }))
}

impl Module for Entropy {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let entropy = number(self.file.read()?.trim_start());
        self.charts.update(cx, &entropy);
        Ok(())
    }
}
