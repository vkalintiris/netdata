// SPDX-License-Identifier: GPL-3.0-or-later
//! `/proc/mdstat`.

use std::path::PathBuf;

use super::proc_module;
use crate::{
    ChartDef, Charts, Cx, Device, Devices, DimensionSpec, DynChart, DynDim, Env, Failure, Instance,
    KeptFile, Module, ModuleDef, Separators, Start, Table, Toggle, Value, decimal, dim, number,
    read_once,
};

pub(super) const MODULE: ModuleDef = proc_module("/proc/mdstat", "mdstat", Start::Module(start));

/// What a check, resync, recovery or reshape says. All zero when there is none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Operation {
    /// Hundredths of a percent.
    check: u64,
    resync: u64,
    recovery: u64,
    reshape: u64,
    finish_seconds: u64,
    speed: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Redundant {
    total: u64,
    in_use: u64,
    operation: Operation,
}

/// One active array of the file.
#[derive(Debug, PartialEq, Eq)]
struct Array<'a> {
    name: &'a str,
    level: &'a str,
    redundant: Option<Redundant>,
}

const WORDS: Separators = Separators::new(":");

/// `[2/1]`: how many disks the array has, and how many of them work.
fn disks(line: &str) -> Option<(u64, u64)> {
    let mut words = WORDS.words(line);
    let (mut before, mut last) = (None, words.next()?);
    for word in words {
        before = Some(last);
        last = word;
    }
    if !last.starts_with('[') {
        return None;
    }
    let (total, rest) = before?.strip_prefix('[')?.split_once('/')?;
    let in_use = rest.split(']').next()?;
    (!total.is_empty() && !in_use.is_empty()).then(|| (number(total), number(in_use)))
}

/// `[==>..]  recovery = 12.6% (370/2930) finish=127.5min speed=33440K/sec`
fn operation(line: &str) -> Operation {
    let mut operation = Operation::default();
    let Some([bar, what, _, percent, _, finish, speed]) = WORDS.first(line) else {
        return operation;
    };
    if !bar.starts_with('[') {
        return operation;
    }
    let percent = (decimal(percent.trim_end_matches('%')) * 100.0) as u64;
    // the fourth character is different in each
    match what.as_bytes().get(3) {
        Some(b'c') => operation.check = percent,
        Some(b'y') => operation.resync = percent,
        Some(b'o') => operation.recovery = percent,
        Some(b'h') => operation.reshape = percent,
        _ => {}
    }
    if let Some(minutes) = finish.strip_prefix("finish=") {
        operation.finish_seconds = (decimal(minutes.trim_end_matches("min")) * 60.0) as u64;
    }
    if let Some(speed) = speed.strip_prefix("speed=") {
        operation.speed = number(speed);
    }
    operation
}

/// The active arrays. The first line has the personalities.
fn parse(text: &str) -> Vec<Array<'_>> {
    let mut lines = text.lines().skip(1).peekable();
    let mut arrays = Vec::new();
    while let Some(line) = lines.next() {
        let mut words = WORDS.words(line);
        let (Some(name), Some(state)) = (words.next(), words.next()) else {
            continue;
        };
        // as `(auto-read-only)`, before the level
        let level = words.find(|word| !word.starts_with('('));
        let Some(level) = level.filter(|_| state.starts_with('a')) else {
            continue;
        };
        let redundant = lines.next().and_then(disks).map(|(total, in_use)| {
            let operation = lines.next().map(operation).unwrap_or_default();
            Redundant {
                total,
                in_use,
                operation,
            }
        });
        arrays.push(Array {
            name,
            level,
            redundant,
        });
    }
    arrays
}

/// The charts of one array. A field is None when the array has not got the chart, or an option switches it off.
#[derive(Default)]
struct Sample {
    /// In use and down.
    disks: Option<(u64, u64)>,
    mismatch: Option<u64>,
    operation: Option<Operation>,
    available: Option<bool>,
}

fn operation_value(sample: &Sample, get: fn(&Operation) -> u64) -> Value {
    Value::or_absent(sample.operation.as_ref().map(get))
}

const CHART: ChartDef<Sample> = ChartDef {
    type_id: "mdstat",
    family: "{}",
    ..ChartDef::LINE
};

static CHARTS: [ChartDef<Sample>; 6] = [
    ChartDef {
        id: "{}_disks",
        context: "md.disks",
        title: "Disks Stats",
        units: "disks",
        priority: 2106,
        kind: nd_base::ChartType::Stacked,
        dims: &[
            dim("inuse").absolute(|s: &Sample| Value::or_absent(s.disks.map(|d| d.0))),
            dim("down").absolute(|s: &Sample| Value::or_absent(s.disks.map(|d| d.1))),
        ],
        ..CHART
    },
    ChartDef {
        id: "{}_mismatch",
        context: "md.mismatch_cnt",
        title: "Mismatch Count",
        units: "unsynchronized blocks",
        priority: 2107,
        dims: &[dim("count").absolute(|s: &Sample| Value::or_absent(s.mismatch))],
        ..CHART
    },
    ChartDef {
        id: "{}_operation",
        context: "md.status",
        title: "Current Status",
        units: "percent",
        priority: 2108,
        dims: &[
            dim("check")
                .scale(1, 100)
                .absolute(|s: &Sample| operation_value(s, |o| o.check)),
            dim("resync")
                .scale(1, 100)
                .absolute(|s: &Sample| operation_value(s, |o| o.resync)),
            dim("recovery")
                .scale(1, 100)
                .absolute(|s: &Sample| operation_value(s, |o| o.recovery)),
            dim("reshape")
                .scale(1, 100)
                .absolute(|s: &Sample| operation_value(s, |o| o.reshape)),
        ],
        ..CHART
    },
    ChartDef {
        id: "{}_finish",
        context: "md.expected_time_until_operation_finish",
        title: "Approximate Time Until Finish",
        units: "seconds",
        priority: 2109,
        dims: &[dim("finish_in").absolute(|s: &Sample| operation_value(s, |o| o.finish_seconds))],
        ..CHART
    },
    ChartDef {
        id: "{}_speed",
        context: "md.operation_speed",
        title: "Operation Speed",
        units: "KiB/s",
        priority: 2110,
        dims: &[dim("speed").absolute(|s: &Sample| operation_value(s, |o| o.speed))],
        ..CHART
    },
    ChartDef {
        id: "{}_availability",
        context: "md.nonredundant",
        title: "Nonredundant Array Availability",
        units: "boolean",
        priority: 2105,
        dims: &[dim("available").absolute(|s: &Sample| Value::or_absent(s.available))],
        ..CHART
    },
];

static HEALTH: ChartDef<()> = ChartDef {
    type_id: "mdstat",
    id: "mdstat_health",
    context: "md.health",
    family: "health",
    title: "Faulty Devices In MD",
    units: "failed disks",
    priority: 2100,
    ..ChartDef::LINE
};

struct Options {
    health: bool,
    nonredundant: bool,
    disks: bool,
    operations: bool,
    mismatch: Toggle,
    obsolete: bool,
    /// With `%s` for the name of the array.
    mismatch_path: String,
}

struct Known {
    redundant: bool,
    obsolete: bool,
    charts: Charts<Sample>,
}

impl Device for Known {
    fn gone(&mut self) {
        if self.obsolete {
            self.charts.obsolete();
        }
    }
}

struct Mdstat {
    file: KeptFile,
    options: Options,
    table: Table<Sample>,
    arrays: Devices<String, Known>,
    health: DynChart,
    /// The arrays that `md.health` had, for when nothing becomes obsolete.
    in_health: Vec<String>,
    /// Decided when the first arrays are seen.
    mismatch: Option<bool>,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let section = env.options();
    let health = section.boolean("faulty devices", true);
    let nonredundant = section.boolean("nonredundant arrays availability", true);
    let mismatch = section.toggle("mismatch count", Toggle::Auto);
    let disks = section.boolean("disk stats", true);
    let operations = section.boolean("operation status", true);
    let obsolete = section.boolean("make charts obsolete", true);
    let path = env.path("filename to monitor", "/proc/mdstat");
    let template = env.host_path("/sys/block/%s/md/mismatch_cnt");
    let mismatch_path = section.text(
        "mismatch_cnt filename to monitor",
        &template.to_string_lossy(),
    );
    let file = KeptFile::open(path)?;
    Ok(Box::new(Mdstat {
        file,
        options: Options {
            health,
            nonredundant,
            disks,
            operations,
            mismatch,
            obsolete,
            mismatch_path,
        },
        table: env.table(&CHARTS),
        arrays: Devices::default(),
        health: env.dynamic(&HEALTH).chart(Instance::default()),
        in_health: Vec::new(),
        mismatch: None,
    }))
}

impl Mdstat {
    fn health(&mut self, cx: &Cx<'_>, arrays: &[Array<'_>]) {
        let failed = |a: &Array<'_>| a.redundant.map(|r| r.total.saturating_sub(r.in_use));
        let any = arrays.iter().any(|a| a.redundant.is_some());
        if !self.options.health || (!any && !self.options.obsolete) {
            return;
        }
        if !self.options.obsolete {
            for array in arrays.iter().filter(|a| a.redundant.is_some()) {
                if !self.in_health.iter().any(|name| name == array.name) {
                    self.in_health.push(array.name.into());
                }
            }
        }
        let now = arrays.iter().filter_map(|a| Some((a.name, failed(a)?)));
        let gone = self.in_health.iter().filter_map(|name| {
            let there = arrays
                .iter()
                .any(|a| a.name == name && a.redundant.is_some());
            (!there).then_some((name.as_str(), Value::Gap))
        });
        let dims = now
            .map(|(name, failed)| (name, Value::from(failed)))
            .chain(gone)
            .map(|(name, value)| DynDim {
                spec: DimensionSpec {
                    id: name,
                    name: "",
                    algorithm: nd_base::Algorithm::Absolute,
                    multiplier: 1,
                    divisor: 1,
                    hidden: false,
                },
                value,
            });
        self.health.update(cx, dims);
    }
}

impl Module for Mdstat {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let text = self.file.read()?.to_owned();
        if text.lines().count() < 2 {
            return Err(Failure::Disable(format!(
                "cannot read '{}': it has less than 2 lines",
                self.file.path().display()
            )));
        }
        let arrays = parse(&text);
        if !arrays.is_empty() && self.mismatch.is_none() {
            self.mismatch = Some(match self.options.mismatch {
                Toggle::Auto => arrays.len() <= 50,
                toggle => toggle != Toggle::No,
            });
        }
        self.health(cx, &arrays);

        let Self {
            options,
            table,
            arrays: known,
            mismatch,
            ..
        } = self;
        known.scan(|known| {
            if !options.obsolete {
                known.keep_all();
            }
            for (at, array) in (0..).zip(&arrays) {
                let new = || Known {
                    redundant: array.redundant.is_some(),
                    obsolete: options.obsolete,
                    charts: table.charts(
                        Instance::new(array.name)
                            .family(format!("{} ({})", array.name, array.level))
                            .priority(at * 10)
                            .label("device", array.name)
                            .label("raid_level", array.level),
                    ),
                };
                let entry = known.visit(array.name, new);
                if entry.redundant != array.redundant.is_some() {
                    entry.gone();
                    *entry = new();
                }

                let mut sample = Sample::default();
                if let Some(redundant) = array.redundant {
                    if options.disks {
                        let down = redundant.total.saturating_sub(redundant.in_use);
                        sample.disks = Some((redundant.in_use, down));
                    }
                    if mismatch == &Some(true) {
                        let path = PathBuf::from(options.mismatch_path.replace("%s", array.name));
                        match read_once(&path) {
                            Ok(count) => sample.mismatch = Some(number(count.trim())),
                            Err(error) => {
                                tracing::error!("cannot read the mismatch count: {error}")
                            }
                        }
                    }
                    if options.operations {
                        sample.operation = Some(redundant.operation);
                    }
                } else if options.nonredundant {
                    sample.available = Some(true);
                }
                entry.charts.update(cx, &sample);
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_of_arrays() {
        let text = "\
Personalities : [raid1] [raid6] [raid5] [raid4] [raid0]
md2 : active raid5 sdd1[3](F) sdc1[1] sdb1[0]
      2095104 blocks super 1.2 level 5, 512k chunk, algorithm 2 [3/2] [UU_]
      [=>...................]  recovery = 12.6% (132096/1047552) finish=127.5min speed=33440K/sec

md1 : active (auto-read-only) raid1 sde1[1] sdf1[0]
      1047552 blocks super 1.2 [2/2] [UU]
      \tresync=PENDING

md3 : active raid0 sdg1[1] sdh1[0]
      2095104 blocks super 1.2 512k chunks

md4 : inactive sdi1[0](S)
      1047552 blocks super 1.2

unused devices: <none>
";
        let redundant = |total, in_use, operation| {
            Some(Redundant {
                total,
                in_use,
                operation,
            })
        };
        let recovery = Operation {
            recovery: 1260,
            finish_seconds: 7650,
            speed: 33440,
            ..Operation::default()
        };
        assert_eq!(
            parse(text),
            [
                ("md2", "raid5", redundant(3, 2, recovery)),
                ("md1", "raid1", redundant(2, 2, Operation::default())),
                ("md3", "raid0", None),
            ]
            .map(|(name, level, redundant)| Array {
                name,
                level,
                redundant
            })
        );
    }
}
