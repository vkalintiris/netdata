// SPDX-License-Identifier: GPL-3.0-or-later
//! `/sys/devices/system/edac/mc`: errors of the memory, by controller and by module. They are looked for once.

use std::{
    fs,
    path::{Path, PathBuf},
};

use super::proc_module;
use crate::{
    ChartDef, Charts, Cx, Env, Failure, Instance, Module, ModuleDef, Start, Value, dim, number,
    read_once,
};

pub(super) const MODULE: ModuleDef =
    proc_module("/sys/devices/system/edac/mc", "edac", Start::Module(start));

/// The counts of one controller or one module of memory.
type Counts<const N: usize> = [Option<u64>; N];

static CONTROLLER: [ChartDef<Counts<4>>; 1] = [ChartDef {
    type_id: "mem",
    id: "edac_{}",
    context: "mem.edac_mc_errors",
    family: "edac",
    title: "Memory Controller (MC) Error Detection And Correction (EDAC) Errors",
    units: "errors",
    priority: 1550,
    dims: &[
        dim("correctable").absolute(|c| Value::or_gap(c[0])),
        dim("uncorrectable").absolute(|c| Value::or_gap(c[1])),
        dim("correctable_noinfo").absolute(|c| Value::or_gap(c[2])),
        dim("uncorrectable_noinfo").absolute(|c| Value::or_gap(c[3])),
    ],
    ..ChartDef::LINE
}];
const CONTROLLER_FILES: [&str; 4] = ["ce_count", "ue_count", "ce_noinfo_count", "ue_noinfo_count"];

static DIMM: [ChartDef<Counts<2>>; 1] = [ChartDef {
    type_id: "mem",
    id: "edac_{}",
    context: "mem.edac_mc_dimm_errors",
    family: "edac",
    title: "DIMM Error Detection And Correction (EDAC) Errors",
    units: "errors",
    priority: 1551,
    dims: &[
        dim("correctable").absolute(|c| Value::or_gap(c[0])),
        dim("uncorrectable").absolute(|c| Value::or_gap(c[1])),
    ],
    ..ChartDef::LINE
}];
const DIMM_FILES: [&str; 2] = ["dimm_ce_count", "dimm_ue_count"];

const CONTROLLER_LABELS: [&str; 3] = ["mc_name", "size_mb", "max_location"];
const DIMM_LABELS: [&str; 6] = [
    "dimm_dev_type",
    "dimm_edac_mode",
    "dimm_label",
    "dimm_location",
    "dimm_mem_type",
    "size",
];

/// One chart with its files.
struct Counter<const N: usize> {
    files: [PathBuf; N],
    charts: Charts<Counts<N>>,
}

impl<const N: usize> Counter<N> {
    fn update(&mut self, cx: &Cx<'_>) -> bool {
        // an empty file has no count
        let counts = self.files.each_ref().map(|file| {
            let text = read_once(file).ok()?;
            text.split_whitespace().next().map(number)
        });
        let any = counts.iter().any(Option::is_some);
        if any {
            self.charts.update(cx, &counts);
        }
        any
    }
}

struct Controller {
    errors: Counter<4>,
    dimms: Vec<Counter<2>>,
}

struct Edac {
    controllers: Vec<Controller>,
}

/// The directories in `dir` whose names are one of the prefixes and a number.
fn numbered(dir: &Path, prefixes: &[&str]) -> std::io::Result<Vec<String>> {
    let entries = fs::read_dir(dir)?.flatten();
    Ok(entries
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| {
            prefixes.iter().any(|prefix| {
                let rest = name.strip_prefix(prefix);
                rest.is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
            })
        })
        .collect())
}

/// The files of a directory, when at least one of them is there.
fn files<const N: usize>(dir: &Path, names: [&str; N]) -> Option<[PathBuf; N]> {
    let files = names.map(|name| dir.join(name));
    files.iter().any(|file| file.exists()).then_some(files)
}

/// Adds the files of `dir` that can be read as labels.
fn labels(instance: Instance, dir: &Path, names: &[&str]) -> Instance {
    names.iter().fold(instance, |instance, name| {
        match read_once(&dir.join(name)) {
            Ok(value) => instance.label(*name, value),
            Err(_) => instance,
        }
    })
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let path = env.path("directory to monitor", "/sys/devices/system/edac/mc");
    let controller_table = env.table(&CONTROLLER);
    let dimm_table = env.table(&DIMM);

    let mut controllers = Vec::new();
    for name in numbered(&path, &["mc"]).map_err(Failure::disable)? {
        let dir = path.join(&name);
        let Some(error_files) = files(&dir, CONTROLLER_FILES) else {
            continue;
        };
        let dimms = numbered(&dir, &["dimm", "rank"]).unwrap_or_default();
        let dimms = dimms.into_iter().filter_map(|dimm| {
            let dir = dir.join(&dimm);
            let files = files(&dir, DIMM_FILES)?;
            let instance = Instance::new(format!("{name}_{dimm}"))
                .label("controller", name.as_str())
                .label("dimm", dimm.as_str());
            Some(Counter {
                files,
                charts: dimm_table.charts(labels(instance, &dir, &DIMM_LABELS)),
            })
        });
        let instance = Instance::new(name.as_str()).label("controller", name.as_str());
        controllers.push(Controller {
            dimms: dimms.collect(),
            errors: Counter {
                files: error_files,
                charts: controller_table.charts(labels(instance, &dir, &CONTROLLER_LABELS)),
            },
        });
    }
    if controllers.is_empty() {
        return Err(Failure::disable("no memory controllers"));
    }
    Ok(Box::new(Edac { controllers }))
}

impl Module for Edac {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        for controller in &mut self.controllers {
            if !controller.errors.update(cx) {
                continue;
            }
            for dimm in &mut controller.dimms {
                dimm.update(cx);
            }
        }
        Ok(())
    }
}
