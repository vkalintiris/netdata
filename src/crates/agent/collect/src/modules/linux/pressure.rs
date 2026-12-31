// SPDX-License-Identifier: GPL-3.0-or-later
//! `/proc/pressure`: the share of time in which tasks waited for a resource.

use super::proc_module;
use crate::{
    ChartDef, Charts, Cx, Dim, Env, Failure, Instance, KeptFile, Module, ModuleDef, Separators,
    Start, Value, dim, number,
};

pub(super) const MODULE: ModuleDef =
    proc_module("/proc/pressure", "pressure", Start::Module(start));

/// The kernel calculates the averages every 2 seconds.
const EVERY: u32 = 2;

/// One line of a file.
struct Line {
    averages: [f64; 3],
    /// Milliseconds.
    total: u64,
}

macro_rules! shares {
    ($kind:literal) => {
        &[
            dim(concat!($kind, " 10"))
                .scale(1, 100)
                .absolute(|l: &Line| Value::scaled(l.averages[0], 100.0)),
            dim(concat!($kind, " 60"))
                .scale(1, 100)
                .absolute(|l: &Line| Value::scaled(l.averages[1], 100.0)),
            dim(concat!($kind, " 300"))
                .scale(1, 100)
                .absolute(|l: &Line| Value::scaled(l.averages[2], 100.0)),
        ]
    };
}
static SOME: &[Dim<Line>] = shares!("some");
static FULL: &[Dim<Line>] = shares!("full");
static STALL: &[Dim<Line>] = &[dim("time").incremental(|l: &Line| l.total.into())];

/// The share and the stall time of one kind of one resource.
macro_rules! charts {
    ($id:literal, $family:literal, $title:literal, $priority:literal, $dims:ident) => {
        [
            ChartDef {
                type_id: "system",
                id: concat!($id, "_pressure"),
                family: $family,
                title: concat!($title, " pressure"),
                units: "percentage",
                priority: $priority,
                dims: $dims,
                ..ChartDef::LINE
            },
            ChartDef {
                type_id: "system",
                id: concat!($id, "_pressure_stall_time"),
                family: $family,
                title: concat!($title, " pressure stall time"),
                units: "ms",
                priority: $priority + 5,
                dims: STALL,
                ..ChartDef::LINE
            },
        ]
    };
}

type Pair = [ChartDef<Line>; 2];

static CPU_SOME: Pair = charts!("cpu_some", "cpu", "CPU some", 140, SOME);
static CPU_FULL: Pair = charts!("cpu_full", "cpu", "CPU full", 150, FULL);
static MEMORY_SOME: Pair = charts!("memory_some", "ram", "Memory some", 240, SOME);
static MEMORY_FULL: Pair = charts!("memory_full", "ram", "Memory full", 250, FULL);
static IO_SOME: Pair = charts!("io_some", "disk", "I/O some", 190, SOME);
static IO_FULL: Pair = charts!("io_full", "disk", "I/O full", 200, FULL);
static IRQ_SOME: Pair = charts!("irq_some", "interrupts", "IRQ some", 1040, SOME);
static IRQ_FULL: Pair = charts!("irq_full", "interrupts", "IRQ full", 1050, FULL);

/// A kind of line: its charts, and whether it is collected when the user says nothing.
type Kind = (&'static str, &'static Pair, bool);

/// The kernel does not count full pressure of the CPU for the whole host, and has no "some" for interrupts.
static RESOURCES: [(&str, [Kind; 2]); 4] = [
    (
        "cpu",
        [("some", &CPU_SOME, true), ("full", &CPU_FULL, false)],
    ),
    (
        "memory",
        [("some", &MEMORY_SOME, true), ("full", &MEMORY_FULL, true)],
    ),
    ("io", [("some", &IO_SOME, true), ("full", &IO_FULL, true)]),
    (
        "irq",
        [("some", &IRQ_SOME, false), ("full", &IRQ_FULL, true)],
    ),
];

struct Resource {
    file: KeptFile,
    /// By the word that starts the line.
    kinds: Vec<(&'static str, Charts<Line>)>,
}

struct Pressure {
    resources: Vec<Resource>,
    collected: bool,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let options = env.options();
    let base = options.text("base path of pressure metrics", "/proc/pressure");
    let mut resources = Vec::new();
    for (name, kinds) in &RESOURCES {
        let mut enabled = Vec::new();
        for (kind, pair, on) in kinds {
            if options.boolean(&format!("enable {name} {kind} pressure"), *on) {
                enabled.push((*kind, env.table(*pair).charts(Instance::default())));
            }
        }
        // old kernels have no pressure of interrupts, or none at all
        if !enabled.is_empty()
            && let Ok(file) = KeptFile::open(env.host_path(&base).join(name))
        {
            resources.push(Resource {
                file,
                kinds: enabled,
            });
        }
    }
    if resources.is_empty() {
        return Err(Failure::disable("no pressure information"));
    }
    Ok(Box::new(Pressure {
        resources,
        collected: false,
    }))
}

/// Rounded as `strtod` does: the value is cut to hundredths after this.
fn average(word: &str) -> f64 {
    word.parse().unwrap_or(0.0)
}

/// `some avg10=0.00 avg60=0.00 avg300=0.00 total=0`, after the first word.
fn parse<'a>(words: &mut impl Iterator<Item = &'a str>) -> Option<Line> {
    let mut value = || {
        words.next()?;
        words.next()
    };
    Some(Line {
        averages: [average(value()?), average(value()?), average(value()?)],
        total: number(value()?) / 1000,
    })
}

impl Module for Pressure {
    fn every(&self) -> u32 {
        EVERY
    }
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let separators = Separators::new("=");
        let mut found = false;
        let mut failed = None;
        for Resource { file, kinds } in &mut self.resources {
            let text = match file.read() {
                Ok(text) => text,
                Err(error) => {
                    failed = Some(error);
                    continue;
                }
            };
            for line in text.lines() {
                let mut words = separators.words(line);
                let Some(kind) = words.next() else { continue };
                let Some((_, charts)) = kinds.iter_mut().find(|(name, _)| *name == kind) else {
                    continue;
                };
                if let Some(line) = parse(&mut words) {
                    charts.update(cx, &line);
                    found = true;
                }
            }
        }
        self.collected |= found;
        match failed {
            _ if found => Ok(()),
            // as with `psi=0`, where the files are there and refuse to be read
            _ if !self.collected => Err(Failure::disable("no pressure information")),
            Some(error) => Err(error.into()),
            None => Ok(()),
        }
    }
}
