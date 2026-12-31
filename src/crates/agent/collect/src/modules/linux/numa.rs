// SPDX-License-Identifier: GPL-3.0-or-later
//! `/sys/devices/system/node`: the memory of each NUMA node.

use std::{fs, path::PathBuf};

use super::proc_module;
use crate::{
    ChartDef, Charts, Cx, Env, Failure, Instance, KeptFile, Module, ModuleDef, Section, Separators,
    Start, Toggle, Value, dim, number,
};

pub(super) const MODULE: ModuleDef = proc_module(SECTION_NAME, "numa", Start::Module(start));

const SECTION_NAME: &str = "/sys/devices/system/node";

/// The directory with the nodes. Also `/proc/vmstat` counts them.
pub(super) struct Nodes {
    pub directory: PathBuf,
    /// The names of those that are there, by number.
    pub names: Vec<String>,
}

pub(super) fn nodes(env: &Env) -> Nodes {
    let section: Section = env.section(&format!("plugin:proc:{SECTION_NAME}"));
    let directory = section.path("directory to monitor", &env.host_path(SECTION_NAME));
    let number_of = |name: &str| {
        let digits = name.strip_prefix("node")?;
        digits
            .starts_with(|c: char| c.is_ascii_digit())
            .then(|| number(digits))
    };
    let mut names: Vec<_> = fs::read_dir(&directory)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter_map(|name| Some((number_of(&name)?, name)))
        .collect();
    names.sort();
    Nodes {
        directory,
        names: names.into_iter().map(|(_, name)| name).collect(),
    }
}

/// `numastat`: events since the host booted.
#[derive(Default)]
struct Stat {
    hit: Option<u64>,
    miss: Option<u64>,
    local: Option<u64>,
    foreign: Option<u64>,
    interleave: Option<u64>,
    other: Option<u64>,
}

/// The `meminfo` of a node, in KiB.
#[derive(Default)]
struct Memory {
    free: Option<u64>,
    used: Option<u64>,
    active_anon: Option<u64>,
    inactive_anon: Option<u64>,
    active_file: Option<u64>,
    inactive_file: Option<u64>,
}

fn gap(value: Option<u64>) -> Value {
    Value::or_gap(value)
}
fn bytes(kib: Option<u64>) -> Value {
    Value::or_gap(kib.map(|kib| kib.wrapping_mul(1024)))
}

static STAT: [ChartDef<Stat>; 1] = [ChartDef {
    type_id: "numa_node_stat",
    id: "{}",
    context: "mem.numa_node_stat",
    family: "numa",
    title: "NUMA Node Memory Allocation Events",
    units: "events/s",
    priority: 1410,
    dims: &[
        dim("numa_hit")
            .named("hit")
            .incremental(|s: &Stat| gap(s.hit)),
        dim("numa_miss")
            .named("miss")
            .incremental(|s: &Stat| gap(s.miss)),
        dim("local_node")
            .named("local")
            .incremental(|s: &Stat| gap(s.local)),
        dim("numa_foreign")
            .named("foreign")
            .incremental(|s: &Stat| gap(s.foreign)),
        dim("interleave_hit")
            .named("interleave")
            .incremental(|s: &Stat| gap(s.interleave)),
        dim("other_node")
            .named("other")
            .incremental(|s: &Stat| gap(s.other)),
    ],
    ..ChartDef::LINE
}];

static MEMORY: [ChartDef<Memory>; 2] = [
    ChartDef {
        type_id: "numa_node_mem_usage",
        id: "{}",
        context: "mem.numa_node_mem_usage",
        family: "numa",
        title: "NUMA Node Memory Usage",
        units: "bytes",
        priority: 1411,
        dims: &[
            dim("MemFree")
                .named("free")
                .absolute(|m: &Memory| bytes(m.free)),
            dim("MemUsed")
                .named("used")
                .absolute(|m: &Memory| bytes(m.used)),
        ],
        ..ChartDef::STACKED
    },
    ChartDef {
        type_id: "numa_node_mem_activity",
        id: "{}",
        context: "mem.numa_node_mem_activity",
        family: "numa",
        title: "NUMA Node Memory Activity",
        units: "bytes",
        priority: 1412,
        dims: &[
            dim("Active(anon)").absolute(|m: &Memory| bytes(m.active_anon)),
            dim("Inactive(anon)").absolute(|m: &Memory| bytes(m.inactive_anon)),
            dim("Active(file)").absolute(|m: &Memory| bytes(m.active_file)),
            dim("Inactive(file)").absolute(|m: &Memory| bytes(m.inactive_file)),
        ],
        ..ChartDef::STACKED
    },
];

fn read_stat(text: &str) -> Stat {
    let mut stat = Stat::default();
    for line in text.lines() {
        let Some([name, value]) = Separators::SPACE.first(line) else {
            continue;
        };
        let slot = match name {
            "numa_hit" => &mut stat.hit,
            "numa_miss" => &mut stat.miss,
            "local_node" => &mut stat.local,
            "numa_foreign" => &mut stat.foreign,
            "interleave_hit" => &mut stat.interleave,
            "other_node" => &mut stat.other,
            _ => continue,
        };
        *slot = Some(number(value));
    }
    stat
}

/// Lines as `Node 0 MemFree: 123 kB`.
fn read_memory(text: &str) -> Memory {
    let mut memory = Memory::default();
    for line in text.lines() {
        let Some([_, _, name, value]) = Separators::new(":").first(line) else {
            continue;
        };
        let slot = match name {
            "MemFree" => &mut memory.free,
            "MemUsed" => &mut memory.used,
            "Active(anon)" => &mut memory.active_anon,
            "Inactive(anon)" => &mut memory.inactive_anon,
            "Active(file)" => &mut memory.active_file,
            "Inactive(file)" => &mut memory.inactive_file,
            _ => continue,
        };
        *slot = Some(number(value));
    }
    memory
}

struct Node {
    stat_file: KeptFile,
    memory_file: KeptFile,
    stat: Charts<Stat>,
    memory: Charts<Memory>,
}

struct Numa {
    nodes: Vec<Node>,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let toggle = env
        .options()
        .toggle("enable per-node numa metrics", Toggle::Auto);
    let found = nodes(env);
    let wanted = toggle == Toggle::Yes || (toggle == Toggle::Auto && found.names.len() >= 2);
    let (stat, memory) = (env.table(&STAT), env.table(&MEMORY));
    let node = |name: &String| {
        let directory = found.directory.join(name);
        let instance = Instance::new(name).label("numa_node", name);
        Some(Node {
            stat_file: KeptFile::open(directory.join("numastat")).ok()?,
            memory_file: KeptFile::open(directory.join("meminfo")).ok()?,
            stat: stat.charts(instance.clone()),
            memory: memory.charts(instance),
        })
    };
    let nodes: Vec<_> = found.names.iter().filter_map(node).collect();
    if !wanted || nodes.is_empty() {
        return Err(Failure::disable("no NUMA nodes to show"));
    }
    Ok(Box::new(Numa { nodes }))
}

impl Module for Numa {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        for node in &mut self.nodes {
            // a node that cannot be read does not stop the others
            if let Ok(text) = node.stat_file.read()
                && !text.is_empty()
            {
                node.stat.update(cx, &read_stat(text));
            }
            if let Ok(text) = node.memory_file.read()
                && !text.is_empty()
            {
                node.memory.update(cx, &read_memory(text));
            }
        }
        Ok(())
    }
}
