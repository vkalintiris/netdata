// SPDX-License-Identifier: GPL-3.0-or-later
//! `/proc/interrupts`.

use std::{collections::BTreeMap, fmt::Write};

use nd_base::Algorithm;

use super::proc_module;
use crate::{
    ChartDef, Cx, DimensionSpec, DynChart, DynDim, DynTable, Env, Failure, Instance, KeptFile,
    Module, ModuleDef, Separators, Start, Switch, Toggle, Value, number,
};

pub(super) const MODULE: ModuleDef =
    proc_module("/proc/interrupts", "interrupts", Start::Module(start));

/// The longest name of a dimension, in bytes.
pub(super) const MAX_NAME: usize = 50;

static SYSTEM: ChartDef<()> = ChartDef {
    type_id: "system",
    id: "interrupts",
    family: "interrupts",
    title: "System interrupts",
    units: "interrupts/s",
    priority: 1000,
    ..ChartDef::STACKED
};

static PER_CORE: ChartDef<()> = ChartDef {
    type_id: "cpu",
    id: "{}",
    context: "cpu.interrupts",
    family: "interrupts",
    title: "CPU Interrupts",
    units: "interrupts/s",
    priority: 1006,
    switch: Switch::OnDemand("interrupts per core", Toggle::No),
    ..ChartDef::STACKED
};

/// The chart of a CPU.
pub(super) fn per_core_instance(cpu: usize, what: &str) -> Instance {
    Instance::new(format!("cpu{cpu}_{what}"))
        .priority(i32::try_from(cpu).unwrap_or(0))
        .label("cpu", format!("cpu{cpu}"))
}

/// The columns of the header.
pub(super) fn cpu_count(text: &str) -> Result<usize, Failure> {
    let header = text.lines().next().unwrap_or_default();
    let cpus = Separators::SPACE
        .words(header)
        .filter(|word| word.starts_with("CPU"))
        .count();
    if cpus == 0 {
        return Err(Failure::disable("no CPU in the header"));
    }
    Ok(cpus)
}

/// At most `max` bytes, without cutting a character.
pub(super) fn truncated(text: &str, max: usize) -> &str {
    let mut end = max.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or_default()
}

/// One line, as ranges into the texts of [`Parsed`].
struct Row {
    id: (usize, usize),
    name: (usize, usize),
    /// Where its counters begin.
    values: usize,
}

/// The lines of the file. It keeps its memory from one sample to the next.
#[derive(Default)]
struct Parsed {
    texts: String,
    rows: Vec<Row>,
    /// `cpus` for each row.
    values: Vec<u64>,
    cpus: usize,
}

fn is_number(word: &str) -> bool {
    !word.is_empty() && word.bytes().all(|b| b.is_ascii_digit())
}

/// The words that say how an interrupt is triggered, also as in `2-edge`.
fn is_trigger(word: &str) -> bool {
    let is = |word: &str| {
        ["edge", "level", "fasteoi"]
            .iter()
            .any(|t| word.eq_ignore_ascii_case(t))
    };
    is(word) || word.rsplit_once('-').is_some_and(|(_, suffix)| is(suffix))
}

/// The end of the description of a numbered interrupt and its number: `eth0_24`.
fn append_name<'a>(name: &mut String, words: impl Iterator<Item = &'a str>, id: &str) {
    let start = name.len();
    for word in words {
        if name.len() > start && !name.ends_with('_') {
            name.push('_');
        }
        for c in word.chars() {
            let c = if c == ':' || c.is_whitespace() {
                '_'
            } else {
                c
            };
            if c != '_' || name.len() == start || !name.ends_with('_') {
                name.push(c);
            }
        }
    }
    let cut = |name: &mut String, max: usize| {
        let length = truncated(&name[start..], max).len();
        name.truncate(start + length);
    };
    cut(name, MAX_NAME);
    if name.len() == start {
        name.push_str(truncated(id, MAX_NAME));
    } else if id.len() >= MAX_NAME {
        name.truncate(start);
        name.push_str(truncated(id, MAX_NAME));
    } else {
        // the number stays, whatever the length of the description
        cut(name, MAX_NAME - id.len() - 1);
        let _ = write!(name, "_{id}");
    }
}

impl Parsed {
    fn parse(&mut self, text: &str, cpus: usize) {
        self.cpus = cpus;
        self.texts.clear();
        self.rows.clear();
        self.values.clear();
        for line in text.lines().skip(1) {
            self.line(line);
        }
    }

    fn line(&mut self, line: &str) {
        let mut words = Separators::SPACE.words(line);
        let Some(first) = words.next() else { return };
        // the kernel prints no space when the first counter fills its column: `IPI1:1282597797`
        let (id, glued) = match first.split_once(':') {
            Some((id, rest)) => (id, is_number(rest).then_some(rest)),
            None => (first, None),
        };
        if id.is_empty() {
            return;
        }
        let values = self.values.len();
        let mut columns = glued.into_iter().chain(words.clone());
        for _ in 0..self.cpus {
            self.values.push(columns.next().map_or(0, number));
        }

        let start = self.texts.len();
        self.texts.push_str(id);
        let id_at = (start, self.texts.len());
        if id.starts_with(|c: char| c.is_ascii_digit()) {
            let skipped = self.cpus - usize::from(glued.is_some());
            // after the counters comes the controller, then the number in the hardware and the trigger
            let mut rest = words.skip(skipped + 1).peekable();
            while rest
                .next_if(|word| is_number(word) || is_trigger(word))
                .is_some()
            {}
            append_name(&mut self.texts, rest, id);
        } else {
            self.texts.push_str(truncated(id, MAX_NAME));
        }
        let name = (id_at.1, self.texts.len());
        self.rows.push(Row {
            id: id_at,
            name,
            values,
        });
    }

    /// The id, the name and the counters of each line.
    fn rows(&self) -> impl Iterator<Item = (&str, &str, &[u64])> {
        let text = |(from, to): (usize, usize)| self.texts.get(from..to).unwrap_or_default();
        self.rows.iter().map(move |row| {
            let values = self.values.get(row.values..row.values + self.cpus);
            (text(row.id), text(row.name), values.unwrap_or_default())
        })
    }
}

fn dimension<'a>(id: &'a str, name: &'a str, value: u64) -> DynDim<'a> {
    DynDim {
        spec: DimensionSpec {
            id,
            name,
            algorithm: Algorithm::Incremental,
            multiplier: 1,
            divisor: 1,
            hidden: false,
        },
        value: Value::from(value),
    }
}

/// The CPUs of the columns of this file. It has only those that are online now, so their numbers may have holes.
fn online_cpus(text: &str) -> impl Iterator<Item = usize> {
    let header = text.lines().next().unwrap_or_default();
    let words = Separators::SPACE.words(header);
    words.filter_map(|word| word.strip_prefix("CPU")?.parse().ok())
}

struct Interrupts {
    file: KeptFile,
    /// The numbers of the CPUs of the columns, at the last sample.
    cpus: Vec<usize>,
    parsed: Parsed,
    system: DynChart,
    per_core: DynTable,
    /// By the number of the CPU.
    cores: BTreeMap<usize, DynChart>,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let per_core = env.dynamic(&PER_CORE);
    let path = env.path("filename to monitor", "/proc/interrupts");
    Ok(Box::new(Interrupts {
        file: KeptFile::open(path)?,
        cpus: Vec::new(),
        parsed: Parsed::default(),
        system: env.dynamic(&SYSTEM).chart(Instance::default()),
        per_core,
        cores: BTreeMap::new(),
    }))
}

impl Module for Interrupts {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let text = self.file.read()?;
        self.cpus.clear();
        self.cpus.extend(online_cpus(text));
        if self.cpus.is_empty() {
            return Err(Failure::disable("no CPU in the header"));
        }
        self.parsed.parse(text, self.cpus.len());
        let parsed = &self.parsed;

        let totals = parsed.rows().filter_map(|(id, name, values)| {
            let total = values.iter().copied().fold(0, u64::wrapping_add);
            (total != 0).then(|| dimension(id, name, total))
        });
        self.system.update(cx, totals);

        let toggle = self.per_core.toggle();
        if toggle == Toggle::No {
            return Ok(());
        }
        for (column, &cpu) in self.cpus.iter().enumerate() {
            let chart = self.cores.entry(cpu).or_insert_with(|| {
                let instance = per_core_instance(cpu, "interrupts");
                self.per_core.chart(instance)
            });
            let dims = parsed.rows().filter_map(|(id, name, values)| {
                let value = values.get(column).copied().unwrap_or(0);
                (toggle == Toggle::Yes || value != 0).then(|| dimension(id, name, value))
            });
            chart.update(cx, dims);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fixture and the expectations of `proc_interrupts_unittest` of C.
    #[test]
    fn ids_names_and_counters_as_in_c() {
        let text = "           CPU0       CPU1\n\
            240:          1          2   PCI-MSI 1572864-edge      mlx5_comp40@pci:0000:86:00.0\n\
            250:          3          4   PCI-MSI 5242880-edge      nvme 0 io5\n  \
              0:          5          6   IO-APIC   2-edge          timer\n  \
              1:          7          8   XT-PIC-XT                 keyboard\n \
             27:          9         10   GICv3     27 Level        arch_timer\n\
            IPI0: 104908982  106865102       Rescheduling interrupts\n\
            IPI1:1282597797 1221739692       Function call interrupts\n\
            260:1234567890         12   PCI-MSI 5242880-edge      nvme 1 io6\n\
            IPI9:garbage         11         12       Malformed interrupts\n\
            IPI8                 21         22       Colonless interrupts\n\
            :1234567890         31         32       Idless interrupts\n";
        let mut parsed = Parsed::default();
        parsed.parse(text, cpu_count(text).unwrap());
        let rows: Vec<_> = parsed.rows().collect();
        let expected: [(&str, &str, &[u64]); 10] = [
            ("240", "mlx5_comp40@pci_0000_86_00.0_240", &[1, 2]),
            ("250", "nvme_0_io5_250", &[3, 4]),
            ("0", "timer_0", &[5, 6]),
            ("1", "keyboard_1", &[7, 8]),
            ("27", "arch_timer_27", &[9, 10]),
            ("IPI0", "IPI0", &[104_908_982, 106_865_102]),
            ("IPI1", "IPI1", &[1_282_597_797, 1_221_739_692]),
            ("260", "nvme_1_io6_260", &[1_234_567_890, 12]),
            ("IPI9", "IPI9", &[11, 12]),
            ("IPI8", "IPI8", &[21, 22]),
        ];
        assert_eq!(rows, expected);
    }

    #[test]
    fn a_cpu_that_is_offline_does_not_move_the_others() {
        let host = tempfile::tempdir().unwrap();
        let proc = host.path().join("proc");
        std::fs::create_dir(&proc).unwrap();
        let file = proc.join("interrupts");
        std::fs::write(
            &file,
            "  CPU0 CPU1 CPU2\nLOC: 1 2 3  Local timer interrupts\n",
        )
        .unwrap();
        let options = [("plugin:proc:/proc/interrupts", "interrupts per core", "yes")];
        let mut rig = crate::Rig::start(&MODULE, host.path(), options).unwrap();
        rig.collect().unwrap();
        std::fs::write(&file, "  CPU0 CPU2\nLOC: 4 5  Local timer interrupts\n").unwrap();
        rig.after(1).unwrap();
        let charts = rig.recorder.charts();
        let last = |id: &str| charts.get(id).and_then(|chart| chart.value("LOC"));
        assert_eq!(last("cpu.cpu2_interrupts"), Some(5));
        assert_eq!(last("cpu.cpu1_interrupts"), Some(2));
    }

    #[test]
    fn a_long_description_keeps_the_number() {
        let mut name = String::new();
        append_name(&mut name, ["x".repeat(80).as_str()].into_iter(), "123");
        assert_eq!(name, format!("{}_123", "x".repeat(46)));
    }
}
