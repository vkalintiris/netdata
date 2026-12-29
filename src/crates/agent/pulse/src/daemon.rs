// SPDX-License-Identifier: GPL-3.0-or-later
//! The process: processor, memory, uptime, threads, runtimes, queues and failures.

use std::{collections::HashMap, path::PathBuf, time::Duration};

use nd_collect::{ChartDef, Cx, Dim, Every, Factor, Instance, Table, Value, dim};
use nix::{
    sys::resource::{Resource, UsageWho, getrlimit, getrusage},
    time::{ClockId, clock_gettime},
};

use crate::{
    Counters, Figures, MlCharts, Queue, Runtime,
    counters::Taken,
    process::{Cpu, Process, Status},
    table::{Tables, counter, netdata, number},
};

const fn cpu_dim(id: &'static str, get: fn(&Cpu) -> Value) -> Dim<Cpu> {
    dim(id).scale(1, 1000).incremental(get)
}

static SERVER_CPU: [ChartDef<Cpu>; 1] = [netdata(ChartDef {
    id: "server_cpu",
    family: "CPU usage",
    title: "Netdata CPU usage",
    units: "milliseconds/s",
    priority: 130000,
    dims: &[
        cpu_dim("user", |c: &Cpu| c.user.into()),
        cpu_dim("system", |c: &Cpu| c.system.into()),
    ],
    ..ChartDef::STACKED
})];

static THREAD_CPU: [ChartDef<Cpu>; 1] = [netdata(ChartDef {
    id: "thread_cpu_{}",
    context: "netdata.thread_cpu",
    family: "CPU usage",
    title: "Netdata CPU usage by kind of thread",
    units: "milliseconds/s",
    priority: 130001,
    dims: &[
        cpu_dim("user", |c: &Cpu| c.user.into()),
        cpu_dim("system", |c: &Cpu| c.system.into()),
    ],
    ..ChartDef::STACKED
})];

struct Daemon {
    uptime: u64,
}

static UPTIME: [ChartDef<Daemon>; 1] = [netdata(ChartDef {
    id: "uptime",
    family: "Uptime",
    title: "Netdata uptime",
    units: "seconds",
    priority: 130150,
    dims: &[number("uptime", |d: &Daemon| d.uptime.into())],
    ..ChartDef::LINE
})];

/// Bytes by subsystem.
struct Memory {
    dbengine: Option<u64>,
    told: crate::Memory,
    other: Option<u64>,
}

static MEMORY: [ChartDef<Memory>; 1] = [netdata(ChartDef {
    id: "memory",
    family: "Memory Usage",
    title: "Netdata Memory",
    units: "bytes",
    priority: 130100,
    dims: &[
        number("dbengine", |m: &Memory| Value::or_absent(m.dbengine)),
        number("rrd", |m: &Memory| Value::or_absent(m.told.rrd)),
        number("sqlite3", |m: &Memory| Value::or_absent(m.told.sqlite3)),
        number("ML", |m: &Memory| Value::or_absent(m.told.ml)),
        number("health", |m: &Memory| Value::or_absent(m.told.health)),
        number("streaming", |m: &Memory| Value::or_absent(m.told.streaming)),
        number("other", |m: &Memory| Value::or_absent(m.other)),
    ],
    ..ChartDef::STACKED
})];

struct Available(Option<u64>);

static AVAILABLE: [ChartDef<Available>; 1] = [netdata(ChartDef {
    id: "out_of_memory_protection",
    family: "Memory Usage",
    title: "Out of Memory Protection",
    units: "bytes",
    priority: 130103,
    dims: &[number("available", |a: &Available| Value::or_absent(a.0))],
    ..ChartDef::AREA
})];

static PROCESS_MEMORY: [ChartDef<Status>; 2] = [
    netdata(ChartDef {
        id: "process_memory",
        family: "Memory Usage",
        title: "Netdata process memory",
        units: "bytes",
        priority: 130104,
        dims: &[
            number("anonymous", |s: &Status| Value::or_absent(s.anonymous)),
            number("file", |s: &Status| Value::or_absent(s.file)),
            number("shared", |s: &Status| Value::or_absent(s.shared)),
            number("swap", |s: &Status| Value::or_absent(s.swap)),
        ],
        ..ChartDef::STACKED
    }),
    netdata(ChartDef {
        id: "process_threads",
        family: "process",
        title: "Netdata threads",
        units: "threads",
        priority: 130105,
        dims: &[number("threads", |s: &Status| Value::or_absent(s.threads))],
        ..ChartDef::LINE
    }),
];

struct Files {
    open: Option<u64>,
    limit: Option<u64>,
}

/// Listing the descriptors costs more than the rest when there are thousands.
const FILES_EVERY: u32 = 10;

static FILES: [ChartDef<Files>; 1] = [netdata(ChartDef {
    id: "process_file_descriptors",
    family: "process",
    title: "Netdata open file descriptors",
    units: "descriptors",
    priority: 130106,
    min_every: FILES_EVERY,
    dims: &[
        number("open", |f: &Files| Value::or_gap(f.open)),
        number("limit", |f: &Files| Value::or_absent(f.limit)),
    ],
    ..ChartDef::LINE
})];

static HEARTBEAT: [ChartDef<Taken>; 1] = [netdata(ChartDef {
    id: "heartbeat",
    family: "heartbeat",
    title: "System clock jitter",
    units: "microseconds",
    priority: 900000,
    dims: &[
        number("min", |t: &Taken| t.min.into()),
        number("max", |t: &Taken| t.max.into()),
        number("average", |t: &Taken| t.average.into()),
    ],
    ..ChartDef::AREA
})];

static RUNTIME: [ChartDef<Runtime>; 2] = [
    netdata(ChartDef {
        id: "runtime_tasks_{}",
        context: "netdata.runtime_tasks",
        family: "runtime",
        title: "Netdata tasks of the async runtime",
        units: "tasks",
        priority: 130700,
        dims: &[
            number("alive", |r: &Runtime| r.alive_tasks.into()),
            number("queued", |r: &Runtime| r.queued_tasks.into()),
        ],
        ..ChartDef::LINE
    }),
    netdata(ChartDef {
        id: "runtime_busy_{}",
        context: "netdata.runtime_busy",
        family: "runtime",
        title: "Netdata busy time of the async runtime",
        units: "percentage",
        priority: 130701,
        // microseconds per second of all workers, as a share of their time
        dims: &[Dim {
            divisor: Factor::Of(|r: &Runtime| {
                i32::try_from(r.workers.max(1))
                    .unwrap_or(i32::MAX)
                    .saturating_mul(10_000)
            }),
            ..counter("busy", |r: &Runtime| r.busy_us.into())
        }],
        ..ChartDef::LINE
    }),
];

static QUEUE: [ChartDef<Queue>; 2] = [
    netdata(ChartDef {
        id: "queue_depth_{}",
        context: "netdata.queue_depth",
        family: "queues",
        title: "Netdata work that waits",
        units: "items",
        priority: 130710,
        dims: &[number("items", |q: &Queue| Value::or_absent(q.depth))],
        ..ChartDef::LINE
    }),
    netdata(ChartDef {
        id: "queue_drops_{}",
        context: "netdata.queue_drops",
        family: "queues",
        title: "Netdata work that was given up",
        units: "items/s",
        priority: 130711,
        dims: &[counter("dropped", |q: &Queue| Value::or_absent(q.dropped))],
        ..ChartDef::LINE
    }),
];

static FAILURES: [ChartDef<crate::Failures>; 1] = [netdata(ChartDef {
    id: "task_failures",
    family: "failures",
    title: "Netdata failures of its tasks",
    units: "events/s",
    priority: 130720,
    dims: &[
        counter("panics", |f: &crate::Failures| f.panics.into()),
        counter("restarts", |f: &crate::Failures| f.restarts.into()),
    ],
    ..ChartDef::LINE
})];

/// The instances of one table that have a label and come and go by their name.
struct Named<S: 'static> {
    table: Table<S>,
    label: &'static str,
    all: HashMap<&'static str, nd_collect::Charts<S>>,
}

impl<S> Named<S> {
    fn new(table: Table<S>, label: &'static str) -> Self {
        Self {
            table,
            label,
            all: HashMap::new(),
        }
    }
    fn update(&mut self, cx: &Cx<'_>, name: &'static str, sample: &S) {
        let (table, label) = (&self.table, self.label);
        self.all
            .entry(name)
            .or_insert_with(|| table.charts(Instance::new(name).label(label, name)))
            .update(cx, sample);
    }
}

fn boot_time() -> Duration {
    clock_gettime(ClockId::CLOCK_BOOTTIME).map_or(Duration::ZERO, Into::into)
}

pub(crate) struct Charts {
    started: Duration,
    /// The clock that never steps, at the last call.
    woke: Option<Duration>,
    process: Process,
    cpu: nd_collect::Charts<Cpu>,
    threads: Named<Cpu>,
    uptime: nd_collect::Charts<Daemon>,
    memory: nd_collect::Charts<Memory>,
    available: nd_collect::Charts<Available>,
    status: nd_collect::Charts<Status>,
    files: nd_collect::Charts<Files>,
    files_due: Every,
    heartbeat: nd_collect::Charts<Taken>,
    runtimes: Named<Runtime>,
    queues: Named<Queue>,
    failures: nd_collect::Charts<crate::Failures>,
    ml: MlCharts,
}

impl Charts {
    pub fn new(tables: &Tables, proc_self: PathBuf) -> Self {
        let once = Instance::default;
        Self {
            started: boot_time(),
            woke: None,
            process: Process::new(proc_self),
            cpu: tables.pulse(&SERVER_CPU).charts(once()),
            threads: Named::new(tables.pulse(&THREAD_CPU), "subsystem"),
            uptime: tables.pulse(&UPTIME).charts(once()),
            memory: tables.pulse(&MEMORY).charts(once()),
            available: tables.pulse(&AVAILABLE).charts(once()),
            status: tables.pulse(&PROCESS_MEMORY).charts(once()),
            files: tables.pulse(&FILES).charts(once()),
            files_due: Every::new(FILES_EVERY),
            heartbeat: tables.pulse(&HEARTBEAT).charts(once()),
            runtimes: Named::new(tables.pulse(&RUNTIME), "runtime"),
            queues: Named::new(tables.pulse(&QUEUE), "queue"),
            failures: tables.pulse(&FAILURES).charts(once()),
            ml: MlCharts::default(),
        }
    }

    pub fn collect(&mut self, cx: &Cx<'_>, counters: &Counters, figures: &Figures, extended: bool) {
        if let Ok(usage) = getrusage(UsageWho::RUSAGE_SELF) {
            let micros = |time: nix::sys::time::TimeVal| {
                let seconds = u64::try_from(time.tv_sec()).unwrap_or(0);
                seconds * 1_000_000 + u64::try_from(time.tv_usec()).unwrap_or(0)
            };
            let sample = Cpu {
                user: micros(usage.user_time()),
                system: micros(usage.system_time()),
            };
            self.cpu.update(cx, &sample);
        }
        for (kind, sample) in self.process.threads() {
            self.threads.update(cx, kind, sample);
        }

        let uptime = boot_time().saturating_sub(self.started).as_secs();
        self.uptime.update(cx, &Daemon { uptime });

        let status = self.process.status();
        self.status.update(cx, &status);
        self.memory.update(cx, &memory(figures, status.resident));
        self.available
            .update(cx, &Available(figures.memory_available));

        if self.files_due.due(&cx.tick) {
            let files = Files {
                open: self.process.open_files(),
                limit: getrlimit(Resource::RLIMIT_NOFILE)
                    .ok()
                    .map(|(soft, _)| soft),
            };
            self.files.update(cx, &files);
        }

        let woke = self.woke.replace(cx.tick.uptime);
        if let Some(woke) = woke {
            let period = Duration::from_secs(cx.tick.update_every.into());
            counters.woke_late((cx.tick.uptime.saturating_sub(woke)).abs_diff(period));
        }
        if extended {
            self.heartbeat.update(cx, &counters.jitter.take());
        }

        for runtime in &figures.runtimes {
            self.runtimes.update(cx, runtime.name, runtime);
        }
        for queue in &figures.queues {
            self.queues.update(cx, queue.name, queue);
        }
        self.failures.update(cx, &figures.failures);

        if extended && let Some(ml) = &figures.ml {
            for (def, values) in nd_ml::charts::pulse_values(&ml.counters, ml.bytes) {
                let update_every = cx.tick.update_every;
                self.ml
                    .local(cx.sink, def, def.id.to_owned(), update_every, values);
            }
        }
    }
}

/// What is told, and the rest of what is resident.
fn memory(figures: &Figures, resident: Option<u64>) -> Memory {
    let dbengine = figures.dbengine.as_ref().map(|d| {
        let e = &d.engine;
        e.hot_bytes + e.dirty_bytes + e.cache.bytes
    });
    let told = figures.memory;
    let known = [
        dbengine,
        told.rrd,
        told.sqlite3,
        told.ml,
        told.health,
        told.streaming,
    ];
    let sum: u64 = known.into_iter().flatten().sum();
    Memory {
        dbengine,
        told,
        other: resident.map(|resident| resident.saturating_sub(sum)),
    }
}
