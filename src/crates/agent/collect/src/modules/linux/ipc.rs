// SPDX-License-Identifier: GPL-3.0-or-later
//! System V semaphores, message queues and shared memory.

use std::path::{Path, PathBuf};

use nd_base::Algorithm;

use super::proc_module;
use crate::{
    ChartDef, Charts, Cx, DimensionSpec, DynChart, DynDim, Env, Every, Failure, Instance, KeptFile,
    Module, ModuleDef, Separators, Start, Switch, Toggle, Value, common::SEMAPHORES, dim, number,
    read_once, sys,
};

pub(super) const MODULE: ModuleDef = proc_module("ipc", "ipc", Start::Module(start));

static ARRAYS: [ChartDef<u64>; 1] = [ChartDef {
    type_id: "system",
    id: "ipc_semaphore_arrays",
    family: "ipc semaphores",
    title: "IPC Semaphore Arrays",
    units: "arrays",
    priority: 1204,
    switch: Switch::YesNo("semaphore totals", true),
    dims: &[dim("arrays").absolute(|n| (*n).into())],
    ..ChartDef::AREA
}];

static MESSAGES: ChartDef<()> = ChartDef {
    type_id: "system",
    id: "message_queue_messages",
    family: "ipc message queues",
    title: "IPC Message Queue Number of Messages",
    units: "messages",
    priority: 1201,
    switch: Switch::YesNo("message queues", true),
    ..ChartDef::STACKED
};

static QUEUE_BYTES: ChartDef<()> = ChartDef {
    type_id: "system",
    id: "message_queue_bytes",
    family: "ipc message queues",
    title: "IPC Message Queue Used Bytes",
    units: "bytes",
    priority: 1202,
    switch: Switch::YesNo("message queues", true),
    ..ChartDef::STACKED
};

/// All shared memory segments together.
#[derive(Default)]
struct Shm {
    segments: u64,
    bytes: u64,
}

static SHARED_MEMORY: [ChartDef<Shm>; 2] = [
    ChartDef {
        type_id: "system",
        id: "shared_memory_segments",
        family: "ipc shared memory",
        title: "IPC Shared Memory Number of Segments",
        units: "segments",
        priority: 1205,
        switch: Switch::YesNo("shared memory totals", true),
        dims: &[dim("segments").absolute(|s: &Shm| s.segments.into())],
        ..ChartDef::STACKED
    },
    ChartDef {
        type_id: "system",
        id: "shared_memory_bytes",
        family: "ipc shared memory",
        title: "IPC Shared Memory Used Bytes",
        units: "bytes",
        priority: 1206,
        switch: Switch::YesNo("shared memory totals", true),
        dims: &[dim("bytes").absolute(|s: &Shm| s.bytes.into())],
        ..ChartDef::STACKED
    },
];

/// The limits change seldom.
const LIMITS_EVERY: u32 = 60;

struct Semaphores {
    limits_file: PathBuf,
    limits: Every,
    /// The most semaphores.
    most: u64,
    used: Charts<u64>,
    arrays: Charts<u64>,
}

/// The most arrays and the most semaphores: from `/proc/sys/kernel/sem`, or else from the kernel.
fn semaphore_limits(file: &Path) -> std::io::Result<(u64, u64)> {
    let text = read_once(file).unwrap_or_default();
    match Separators::SPACE.first(&text) {
        Some([_, semaphores, _, arrays]) => Ok((number(arrays), number(semaphores))),
        None => sys::semaphore_limits(),
    }
}

impl Semaphores {
    fn new(env: &Env) -> Option<Self> {
        let used = env.table(&SEMAPHORES);
        let arrays = env.table(&ARRAYS);
        if used.is_all_off() {
            return None;
        }
        let limits_file = env.host_path("/proc/sys/kernel/sem");
        let check = semaphore_limits(&limits_file).and_then(|_| sys::semaphores_used());
        if let Err(error) = check {
            tracing::error!("no semaphores: {error}");
            return None;
        }
        Some(Self {
            limits_file,
            limits: Every::new(LIMITS_EVERY),
            most: 0,
            used: used.charts(Instance::default()),
            arrays: arrays.charts(Instance::default()),
        })
    }

    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        if self.limits.due(&cx.tick) {
            let (arrays, semaphores) = semaphore_limits(&self.limits_file)?;
            self.most = semaphores;
            cx.sink
                .host_variable("ipc_semaphores_max", semaphores as f64);
            cx.sink
                .host_variable("ipc_semaphores_arrays_max", arrays as f64);
        }
        let (arrays, semaphores) = sys::semaphores_used()?;
        self.used.update(cx, &semaphores);
        self.arrays.update(cx, &arrays);
        Ok(())
    }
}

/// The id, the bytes and the messages of each queue of `/proc/sysvipc/msg`, the newest first: C adds the dimensions in
/// that order.
fn queues(text: &str) -> impl Iterator<Item = (&str, u64, u64)> {
    text.rsplit('\n').filter_map(|line| {
        let words = Separators::new(":");
        let [_, id, _, bytes, messages, ..] = words.first::<14>(line)?;
        // the header has a word here
        id.starts_with(|c: char| c.is_ascii_digit())
            .then(|| (id, number(bytes), number(messages)))
    })
}

struct Queues {
    file: KeptFile,
    /// With more queues than this, they are not shown at all.
    limit: usize,
    messages: DynChart,
    bytes: DynChart,
}

impl Queues {
    /// False when there are too many.
    fn collect(&mut self, cx: &Cx<'_>) -> Result<bool, Failure> {
        let text = self.file.read()?;
        let count = queues(text).count();
        if count > self.limit {
            tracing::info!(
                "{count} message queues, more than {}: they are not shown",
                self.limit
            );
            self.messages.obsolete();
            self.bytes.obsolete();
            return Ok(false);
        }
        let dimension = |id, value: u64| DynDim {
            spec: DimensionSpec {
                id,
                name: "",
                algorithm: Algorithm::Absolute,
                multiplier: 1,
                divisor: 1,
                hidden: false,
            },
            value: Value::from(value),
        };
        let messages = queues(text).map(|(id, _, messages)| dimension(id, messages));
        self.messages.update(cx, messages);
        let bytes = queues(text).map(|(id, bytes, _)| dimension(id, bytes));
        self.bytes.update(cx, bytes);
        Ok(true)
    }
}

/// Segments are listed one on each line, after the header.
fn shared_memory(text: &str) -> Shm {
    let mut shm = Shm::default();
    for line in text.lines().skip(1) {
        let words = Separators::new(":");
        if let Some([_, _, _, size, ..]) = words.first::<16>(line) {
            shm.segments += 1;
            shm.bytes = shm.bytes.wrapping_add(number(size));
        }
    }
    shm
}

struct Ipc {
    semaphores: Option<Semaphores>,
    queues: Option<Queues>,
    shared: Option<(KeptFile, Charts<Shm>)>,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let messages = env.dynamic(&MESSAGES);
    let bytes = env.dynamic(&QUEUE_BYTES);
    let semaphores = Semaphores::new(env);
    let shared = env.table(&SHARED_MEMORY);
    let messages_path = env.path("msg filename to monitor", "/proc/sysvipc/msg");
    let shared_path = env.path("shm filename to monitor", "/proc/sysvipc/shm");
    let limit = env.options().number("max dimensions in memory allowed", 50);
    let open = |path: PathBuf, wanted: bool| {
        let file = wanted.then(|| KeptFile::open(path))?;
        file.map_err(|error| tracing::error!("{error}")).ok()
    };
    let queues = open(messages_path, messages.toggle() != Toggle::No).map(|file| Queues {
        file,
        limit: usize::try_from(limit).unwrap_or(0),
        messages: messages.chart(Instance::default()),
        bytes: bytes.chart(Instance::default()),
    });
    let shared = open(shared_path, !shared.is_all_off())
        .map(|file| (file, shared.charts(Instance::default())));
    if semaphores.is_none() && queues.is_none() && shared.is_none() {
        return Err(Failure::disable("nothing of IPC is collected"));
    }
    Ok(Box::new(Ipc {
        semaphores,
        queues,
        shared,
    }))
}

impl Module for Ipc {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        // each part is collected also when another one fails
        let semaphores = self.semaphores.as_mut().map(|s| s.collect(cx));
        if let Some(queues) = &mut self.queues {
            match queues.collect(cx) {
                Ok(false) => self.queues = None,
                Ok(true) => {}
                Err(error) => return Err(error),
            }
        }
        if let Some((file, charts)) = &mut self.shared {
            let shm = shared_memory(file.read()?);
            charts.update(cx, &shm);
        }
        semaphores.unwrap_or(Ok(()))
    }
}
