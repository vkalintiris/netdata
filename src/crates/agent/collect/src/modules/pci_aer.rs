// SPDX-License-Identifier: GPL-3.0-or-later
//! `/sys/devices/pci*`: the errors that PCI Express devices report (AER). The files are looked for once.

use std::{
    fs,
    path::{Path, PathBuf},
};

use indexmap::IndexMap;
use nd_base::Algorithm;

use nd_text::sanitize;

use crate::{
    ChartDef, Cx, DimensionSpec, DynChart, DynDim, DynTable, Env, Failure, Instance, KeptFile,
    Module, ModuleDef, Separators, Start, Value, number,
};

pub(super) const MODULE: ModuleDef =
    ModuleDef::proc("/sys/devices/pci/aer", "pci_aer", Start::Module(start));

/// The section of the two switches, which is not the one of the path.
const SWITCHES: &str = "plugin:proc:/sys/class/pci/aer";
const DEEPEST: u32 = 100;

struct Kind {
    file: &'static str,
    /// Of a root port: the file holds one total. Otherwise it has a count for each kind of error.
    total: bool,
    chart: ChartDef<()>,
}

const fn aer(context: &'static str, title: &'static str) -> ChartDef<()> {
    ChartDef {
        type_id: "pci",
        id: "{}",
        context,
        family: "aer",
        title,
        units: "errors/s",
        priority: 100_000,
        ..ChartDef::LINE
    }
}

const fn of_slot(file: &'static str, context: &'static str, title: &'static str) -> Kind {
    Kind {
        file,
        total: false,
        chart: aer(context, title),
    }
}

const fn of_root_port(file: &'static str, context: &'static str, title: &'static str) -> Kind {
    Kind {
        file,
        total: true,
        chart: aer(context, title),
    }
}

static KINDS: [Kind; 5] = [
    of_slot(
        "aer_dev_nonfatal",
        "pci.aer_nonfatal",
        "PCI Advanced Error Reporting (AER) Non-Fatal Errors",
    ),
    of_slot(
        "aer_dev_correctable",
        "pci.aer_correctable",
        "PCI Advanced Error Reporting (AER) Correctable Errors",
    ),
    of_slot(
        "aer_dev_fatal",
        "pci.aer_fatal",
        "PCI Advanced Error Reporting (AER) Fatal Errors",
    ),
    of_root_port(
        "aer_rootport_total_err_cor",
        "pci.rootport_aer_correctable",
        "PCI Root-Port Advanced Error Reporting (AER) Correctable Errors",
    ),
    of_root_port(
        "aer_rootport_total_err_fatal",
        "pci.rootport_aer_fatal",
        "PCI Root-Port Advanced Error Reporting (AER) Fatal Errors",
    ),
];

/// One file and its chart.
struct Source {
    file: KeptFile,
    total: bool,
    chart: DynChart,
    /// The names of the errors, in the order they came, with their last counts.
    counts: IndexMap<String, Option<u64>>,
}

impl Source {
    fn update(&mut self, cx: &Cx<'_>) {
        let Ok(text) = self.file.read() else { return };
        if text.split_whitespace().next().is_none() {
            return;
        }
        self.counts.values_mut().for_each(|count| *count = None);
        let mut set = |name: &str, value: &str| {
            let value = Some(number(value));
            match self.counts.get_mut(name) {
                Some(count) => *count = value,
                None => {
                    self.counts.insert(name.to_owned(), value);
                }
            }
        };
        if self.total {
            if let Some(value) = text
                .lines()
                .next()
                .unwrap_or_default()
                .split_whitespace()
                .next()
            {
                set("count", value);
            }
        } else {
            for line in text.lines() {
                let mut words = Separators::SPACE.words(line);
                if let (Some(name), Some(value), None) = (words.next(), words.next(), words.next())
                    && !name.starts_with("TOTAL_")
                {
                    set(name, value);
                }
            }
        }
        let dims = self.counts.iter().map(|(name, count)| DynDim {
            spec: DimensionSpec {
                id: name,
                name: "",
                algorithm: Algorithm::Incremental,
                multiplier: 1,
                divisor: 1,
                hidden: false,
            },
            value: Value::or_gap(*count),
        });
        self.chart.update(cx, dims);
    }
}

struct PciAer {
    sources: Vec<Source>,
}

/// Looks for the wanted files below `dir`, which is `depth` directories below the one of the option.
fn find(
    dir: &Path,
    depth: u32,
    wanted: &[&'static Kind],
    found: &mut Vec<(PathBuf, &'static Kind)>,
) {
    if depth > DEEPEST {
        return;
    }
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            tracing::info!(source = "collector", "{}: {error}", dir.display());
            return;
        }
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        // links would lead back up
        if kind.is_dir() && !name.as_encoded_bytes().starts_with(b".") {
            find(&entry.path(), depth + 1, wanted, found);
        } else if kind.is_file()
            && let Some(kind) = wanted.iter().find(|kind| name == kind.file)
        {
            found.push((entry.path(), kind));
        }
    }
}

/// The chart of a file: its id and its labels come from the directory of the device.
fn source(base: &Path, path: PathBuf, kind: &'static Kind, table: &DynTable) -> Option<Source> {
    let dir = path.parent()?;
    let device = dir.strip_prefix(base).unwrap_or(dir).to_string_lossy();
    let context = kind.chart.context.strip_prefix("pci.")?;
    let id = sanitize::fix_chart_name(format!("{context}_{device}"));
    let mut instance = Instance::new(String::from_utf8_lossy(&id)).label("device", device.as_ref());
    if let Ok(driver) = fs::read_link(dir.join("driver"))
        && let Some(driver) = driver.file_name()
    {
        instance = instance.label("driver", driver.to_string_lossy());
    }
    Some(Source {
        file: KeptFile::open(&path).ok()?,
        total: kind.total,
        chart: table.chart(instance),
        counts: IndexMap::new(),
    })
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    // only hardware has these errors
    let virtualization = env.setup.shared.virtualization.get();
    let bare_metal = virtualization.is_some_and(|name| name == "none");
    let switches = env.section(SWITCHES);
    let root_ports = switches.boolean("enable root ports", bare_metal);
    let slots = switches.boolean("enable pci slots", false);
    if !root_ports && !slots {
        return Err(Failure::disable("switched off"));
    }
    let base = env.path("directory to monitor", "/sys/devices");

    let wanted: Vec<&Kind> = KINDS
        .iter()
        .filter(|kind| if kind.total { root_ports } else { slots })
        .collect();
    let mut found = Vec::new();
    for entry in fs::read_dir(&base).map_err(Failure::disable)?.flatten() {
        let name = entry.file_name();
        let bus = name.to_str().and_then(|name| name.strip_prefix("pci"));
        if bus.is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
            && entry.file_type().is_ok_and(|kind| kind.is_dir())
        {
            find(&entry.path(), 1, &wanted, &mut found);
        }
    }

    let tables = KINDS.each_ref().map(|kind| env.dynamic(&kind.chart));
    let sources: Vec<Source> = found
        .into_iter()
        .filter_map(|(path, kind)| {
            let at = KINDS.iter().position(|of| of.file == kind.file)?;
            source(&base, path, kind, tables.get(at)?)
        })
        .collect();
    if sources.is_empty() {
        return Err(Failure::disable("no device reports errors"));
    }
    Ok(Box::new(PciAer { sources }))
}

impl Module for PciAer {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        self.sources.iter_mut().for_each(|source| source.update(cx));
        Ok(())
    }
}
