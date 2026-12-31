// SPDX-License-Identifier: GPL-3.0-or-later
//! `/proc/sys/fs/file-nr`: open files of the whole system.

use super::proc_module;
use crate::{
    ChartDef, Charts, Cx, Env, Failure, Instance, KeptFile, Module, ModuleDef, Separators, Start,
    Value, dim, number,
};

pub(super) const MODULE: ModuleDef =
    proc_module("/proc/sys/fs/file-nr", "file-nr", Start::Module(start));

struct Files {
    used: u64,
    max: u64,
}

static CHARTS: [ChartDef<Files>; 2] = [
    ChartDef {
        type_id: "system",
        id: "file_nr_used",
        family: "files",
        title: "File Descriptors",
        units: "files",
        priority: 1000,
        dims: &[dim("used").absolute(|f| f.used.into())],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "system",
        id: "file_nr_utilization",
        family: "files",
        title: "File Descriptors Utilization",
        units: "percentage",
        priority: 1001,
        dims: &[dim("utilization")
            .scale(1, 10_000)
            .absolute(|f| Value::scaled(f.used as f64 * 100.0 / f.max as f64, 10_000.0))],
        ..ChartDef::LINE
    },
];

struct FileNr {
    file: KeptFile,
    charts: Charts<Files>,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let path = env.path("filename to monitor", "/proc/sys/fs/file-nr");
    Ok(Box::new(FileNr {
        file: KeptFile::open(path)?,
        charts: env.table(&CHARTS).charts(Instance::default()),
    }))
}

impl Module for FileNr {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let text = self.file.read()?;
        let [allocated, unused, max] = Separators::SPACE
            .first(text)
            .ok_or_else(|| Failure::Skip("file-nr has less than 3 numbers".into()))?;
        let files = Files {
            used: number(allocated).saturating_sub(number(unused)),
            max: number(max),
        };
        self.charts.update(cx, &files);
        Ok(())
    }
}
