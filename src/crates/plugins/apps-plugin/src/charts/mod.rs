// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of a target. All families have the same ones, under another type and with another label.

use nd_plugin::{ChartDef, Charts, Cx, Dim, Env, Instance, Table, Value, dim};

use crate::{
    counters::{Cpu, Faults},
    ebpf::Available,
    files::{FileKind, KINDS},
    normalize::{Share, Shares},
    options::{Files, Settings},
    system::Known,
    targets::{Target, Targets},
    usage::Usage,
};

mod ebpf;
pub mod own;
#[cfg(test)]
mod tests;

/// How often a percent of a processor goes into a rate.
const PERCENT: i32 = 10_000_000;
/// The same for one event in a second. See [`crate::counters::DETAIL`].
const EVENT: i32 = 10_000;
const KIB: i32 = 1024 * EVENT;
const MIB: i32 = 1024 * 1024;

/// What a target shows at one moment.
struct Sample {
    usage: Usage,
    shares: Shares,
    with: With,
    ebpf: Available,
}

#[derive(Clone, Copy)]
struct With {
    known: Known,
    children: bool,
    guests: bool,
    proportional: bool,
    detailed_uptime: bool,
}

impl Sample {
    /// While a target has no process, only their number is shown.
    fn when_used(&self, value: impl Into<Value>) -> Value {
        if self.usage.processes == 0 {
            Value::Gap
        } else {
            value.into()
        }
    }

    fn cpu(&self, time: fn(&Cpu) -> u64, share: fn(&Share) -> f64) -> Value {
        let rates = &self.usage.rates;
        let own = time(&rates.own.cpu) as f64 * share(&self.shares.own);
        let children = time(&rates.children.cpu) as f64 * share(&self.shares.children);
        self.with_children(own, children)
    }

    fn faults(&self, count: fn(&Faults) -> u64) -> Value {
        let rates = &self.usage.rates;
        let own = count(&rates.own.faults) as f64 * self.shares.own.faults;
        let children = count(&rates.children.faults) as f64 * self.shares.children.faults;
        self.with_children(own, children)
    }

    fn with_children(&self, own: f64, children: f64) -> Value {
        let children = if self.with.children { children } else { 0.0 };
        self.when_used(Value::scaled(own + children, 1.0))
    }
}

/// `{}` is the target in the id, the kind of the family in the type and the context, and its name in the title.
static USAGE: [ChartDef<Sample>; 16] = [
    ChartDef {
        type_id: "{}",
        id: "{}_cpu_utilization",
        context: "{}.cpu_utilization",
        family: "cpu",
        title: "{} CPU utilization (100% = 1 core)",
        units: "percentage",
        priority: 20001,
        dims: &[
            dim("user")
                .scale(1, PERCENT)
                .absolute(|s| s.cpu(|t| t.user, |s| s.user)),
            dim("system")
                .scale(1, PERCENT)
                .absolute(|s| s.cpu(|t| t.system, |s| s.system)),
        ],
        ..ChartDef::STACKED
    },
    ChartDef {
        type_id: "{}",
        id: "{}_cpu_guest_utilization",
        context: "{}.cpu_guest_utilization",
        family: "cpu",
        // the misspelled word is part of what dashboards know
        title: "{} CPU guest utlization (100% = 1 core)",
        units: "percentage",
        priority: 20005,
        when: Some(|s| s.with.known.guests && s.with.guests),
        dims: &[dim("guest")
            .scale(1, PERCENT)
            .absolute(|s| s.cpu(|t| t.guest, |s| s.guest))],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "{}",
        id: "{}_cpu_context_switches",
        context: "{}.cpu_context_switches",
        family: "cpu",
        title: "{} CPU context switches",
        units: "switches/s",
        priority: 20010,
        when: Some(|s| s.with.known.switches),
        dims: &[
            dim("voluntary")
                .scale(1, EVENT)
                .absolute(|s| s.when_used(s.usage.rates.switches.voluntary)),
            dim("involuntary").scale(1, EVENT).absolute(|s| {
                if s.with.known.involuntary_switches {
                    s.when_used(s.usage.rates.switches.involuntary)
                } else {
                    Value::Absent
                }
            }),
        ],
        ..ChartDef::STACKED
    },
    ChartDef {
        type_id: "{}",
        id: "{}_mem_private_usage",
        context: "{}.mem_private_usage",
        family: "mem",
        title: "{} memory usage without shared",
        units: "MiB",
        priority: 20050,
        when: Some(|s| !s.with.known.resident_is_private),
        dims: &[dim("mem").scale(1, MIB).absolute(|s| {
            let memory = &s.usage.memory;
            s.when_used(memory.resident.saturating_sub(memory.shared))
        })],
        ..ChartDef::AREA
    },
    ChartDef {
        type_id: "{}",
        id: "{}_estimated_mem_usage",
        context: "{}.estimated_mem_usage",
        family: "mem",
        title: "{} estimated memory usage (RSS with shared scaling)",
        units: "MiB",
        priority: 20055,
        when: Some(|s| s.with.proportional),
        dims: &[dim("mem")
            .scale(1, MIB)
            .absolute(|s| s.when_used(s.usage.estimated))],
        ..ChartDef::AREA
    },
    ChartDef {
        type_id: "{}",
        id: "{}_mem_usage",
        context: "{}.mem_usage",
        family: "mem",
        title: "{} memory RSS usage",
        units: "MiB",
        priority: 20055,
        dims: &[dim("rss")
            .scale(1, MIB)
            .absolute(|s| s.when_used(s.usage.memory.resident))],
        ..ChartDef::AREA
    },
    ChartDef {
        type_id: "{}",
        id: "{}_vmem_usage",
        context: "{}.vmem_usage",
        family: "mem",
        title: "{} virtual memory size",
        units: "MiB",
        priority: 20065,
        dims: &[dim("vmem")
            .scale(1, MIB)
            .absolute(|s| s.when_used(s.usage.memory.virtual_size))],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "{}",
        id: "{}_mem_page_faults",
        context: "{}.mem_page_faults",
        family: "mem",
        title: "{} memory page faults",
        units: "pgfaults/s",
        priority: 20060,
        dims: &[
            dim("minor")
                .scale(1, EVENT)
                .absolute(|s| s.faults(|f| f.minor)),
            dim("major").scale(1, EVENT).absolute(|s| {
                if s.with.known.major_faults {
                    s.faults(|f| f.major)
                } else {
                    Value::Absent
                }
            }),
        ],
        ..ChartDef::STACKED
    },
    ChartDef {
        type_id: "{}",
        id: "{}_swap_usage",
        context: "{}.swap_usage",
        family: "mem",
        title: "{} swap usage",
        units: "MiB",
        priority: 20065,
        when: Some(|s| s.with.known.swap && !s.with.known.swap_is_committed),
        dims: &[dim("swap")
            .scale(1, MIB)
            .absolute(|s| s.when_used(s.usage.memory.swap))],
        ..ChartDef::AREA
    },
    ChartDef {
        type_id: "{}",
        id: "{}_swap_usage",
        context: "{}.swap_usage",
        family: "mem",
        title: "{} private committed memory",
        units: "MiB",
        priority: 20065,
        when: Some(|s| s.with.known.swap && s.with.known.swap_is_committed),
        dims: &[dim("swap")
            .scale(1, MIB)
            .absolute(|s| s.when_used(s.usage.memory.swap))],
        ..ChartDef::AREA
    },
    ChartDef {
        type_id: "{}",
        id: "{}_disk_physical_io",
        context: "{}.disk_physical_io",
        family: "disk",
        title: "{} disk physical IO",
        units: "KiB/s",
        priority: 20100,
        when: Some(|s| s.with.known.physical_io),
        dims: &[
            dim("reads")
                .scale(1, KIB)
                .absolute(|s| s.when_used(s.usage.rates.io.physical_read)),
            dim("writes")
                .scale(-1, KIB)
                .absolute(|s| s.when_used(s.usage.rates.io.physical_written)),
        ],
        ..ChartDef::AREA
    },
    ChartDef {
        type_id: "{}",
        id: "{}_disk_logical_io",
        context: "{}.disk_logical_io",
        family: "disk",
        title: "{} disk logical IO",
        units: "KiB/s",
        priority: 20105,
        dims: &[
            dim("reads")
                .scale(1, KIB)
                .absolute(|s| s.when_used(s.usage.rates.io.logical_read)),
            dim("writes")
                .scale(-1, KIB)
                .absolute(|s| s.when_used(s.usage.rates.io.logical_written)),
        ],
        ..ChartDef::AREA
    },
    ChartDef {
        type_id: "{}",
        id: "{}_processes",
        context: "{}.processes",
        family: "processes",
        title: "{} processes",
        units: "processes",
        priority: 20150,
        dims: &[dim("processes").absolute(|s| s.usage.processes.into())],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "{}",
        id: "{}_threads",
        context: "{}.threads",
        family: "processes",
        title: "{} threads",
        units: "threads",
        priority: 20155,
        dims: &[dim("threads").absolute(|s| s.usage.threads.into())],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "{}",
        id: "{}_uptime",
        context: "{}.uptime",
        family: "uptime",
        title: "{} uptime",
        units: "seconds",
        priority: 20250,
        dims: &[dim("uptime").absolute(|s| s.when_used(s.usage.uptime_max))],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "{}",
        id: "{}_uptime_summary",
        context: "{}.uptime_summary",
        family: "uptime",
        title: "{} uptime summary",
        units: "seconds",
        priority: 20255,
        when: Some(|s| s.with.detailed_uptime),
        dims: &[
            dim("min").absolute(|s| s.when_used(s.usage.uptime_min)),
            dim("avg").absolute(|s| s.when_used(s.usage.uptime_average())),
            dim("max").absolute(|s| s.when_used(s.usage.uptime_max)),
        ],
        ..ChartDef::AREA
    },
];

const fn open_files<const KIND: usize>() -> Dim<Sample> {
    #[expect(clippy::indexing_slicing, reason = "it is done by the compiler")]
    let name = KINDS[KIND].dimension;
    dim(name).absolute(|s| s.when_used(s.usage.files.of(KIND)))
}

static OPEN_FILES: [Dim<Sample>; KINDS.len()] = [
    open_files::<{ FileKind::File as usize }>(),
    open_files::<{ FileKind::Socket as usize }>(),
    open_files::<{ FileKind::Pipe as usize }>(),
    open_files::<{ FileKind::Inotify as usize }>(),
    open_files::<{ FileKind::Event as usize }>(),
    open_files::<{ FileKind::Timer as usize }>(),
    open_files::<{ FileKind::Signal as usize }>(),
    open_files::<{ FileKind::EventPoll as usize }>(),
    open_files::<{ FileKind::Other as usize }>(),
];

static FILES: [ChartDef<Sample>; 2] = [
    ChartDef {
        type_id: "{}",
        id: "{}_fds_open_limit",
        context: "{}.fds_open_limit",
        family: "fds",
        title: "{} open file descriptors limit",
        units: "%",
        priority: 20200,
        when: Some(|s| s.with.known.files_limit),
        dims: &[dim("limit")
            .scale(1, 100)
            .absolute(|s| s.when_used(Value::scaled(s.usage.files_limit_percent, 100.0)))],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "{}",
        id: "{}_fds_open",
        context: "{}.fds_open",
        family: "fds",
        title: "{} open files descriptors",
        units: "fds",
        priority: 20210,
        dims: &OPEN_FILES,
        ..ChartDef::STACKED
    },
];

static HANDLES: [ChartDef<Sample>; 1] = [ChartDef {
    type_id: "{}",
    id: "{}_fds_open",
    context: "{}.fds_open",
    family: "fds",
    title: "{} open files descriptors",
    units: "fds",
    priority: 20210,
    dims: &[dim("handles").absolute(|s| s.when_used(s.usage.handles))],
    ..ChartDef::STACKED
}];

/// The charts of one target. Dropping them leaves them as they are.
pub struct TargetCharts {
    usage: Charts<Sample>,
    /// Of open files, or of handles. None when nobody looks at them.
    files: Option<Charts<Sample>>,
    /// Only applications have what the eBPF plugin counts.
    ebpf: Option<ebpf::EbpfCharts>,
}

impl TargetCharts {
    /// The target ended.
    pub fn obsolete(&mut self) {
        self.usage.obsolete();
        if let Some(files) = &mut self.files {
            files.obsolete();
        }
        if let Some(ebpf) = &mut self.ebpf {
            ebpf.obsolete();
        }
    }
}

/// Makes the charts of targets and brings them up to date.
pub struct ChartMaker {
    usage: Table<Sample>,
    /// Of open files, or of handles. None when nobody looks at them.
    files: Option<Table<Sample>>,
    ebpf: ebpf::EbpfTables,
    with: With,
}

/// The things that are the same for all targets in one update.
#[derive(Clone, Copy)]
pub struct Moment {
    pub shares: Shares,
    pub ebpf: Available,
}

/// The title and the label of a family.
fn texts(kind: &str, known: Known) -> (&'static str, &'static str) {
    match kind {
        "app" => ("Applications Groups", "app_group"),
        "service" => ("Windows Service", "service"),
        "user" if !known.user_groups => ("User Processes", "user"),
        "user" => ("User", "user"),
        _ => ("User Group", "user_group"),
    }
}

impl ChartMaker {
    pub fn new<X>(env: &Env<X>, known: Known, settings: &Settings, proportional: bool) -> Self {
        Self {
            usage: env.table(&USAGE),
            files: match settings.files {
                _ if known.handles => Some(env.table(&HANDLES)),
                Files::No => None,
                Files::Yes | Files::Auto => Some(env.table(&FILES)),
            },
            ebpf: ebpf::EbpfTables::new(env),
            with: With {
                known,
                children: settings.children,
                guests: settings.guests,
                proportional,
                detailed_uptime: settings.detailed_uptime,
            },
        }
    }

    /// The charts of a target begin with its first process.
    pub fn update(&self, cx: &Cx<'_>, targets: &mut Targets, moment: Moment) {
        if !targets.with_charts {
            return;
        }
        let kind = targets.kind;
        for target in targets.iter_mut() {
            if target.charts.is_none() && target.usage.processes == 0 {
                continue;
            }
            let sample = Sample {
                usage: target.usage.clone(),
                shares: moment.shares,
                with: self.with,
                ebpf: moment.ebpf,
            };
            if target.charts.is_none() {
                target.charts = Some(self.charts_of(kind, target));
            }
            let Some(charts) = &mut target.charts else {
                continue;
            };
            charts.usage.update(cx, &sample);
            if let Some(files) = &mut charts.files {
                files.update(cx, &sample);
            }
            if let Some(ebpf) = &mut charts.ebpf {
                ebpf.update(cx, &sample);
            }
        }
    }

    fn charts_of(&self, kind: &'static str, target: &Target) -> TargetCharts {
        let (title, label) = texts(kind, self.with.known);
        let instance = Instance::new(&*target.chart_name)
            .type_id(kind)
            .context(kind)
            .title(title)
            .label(label, &*target.name);
        TargetCharts {
            ebpf: (kind == "app").then(|| self.ebpf.charts(&instance)),
            files: self
                .files
                .as_ref()
                .map(|files| files.charts(instance.clone())),
            usage: self.usage.charts(instance),
        }
    }
}
