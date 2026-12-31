// SPDX-License-Identifier: GPL-3.0-or-later
//! The columns of the table, each with the value that it shows for a process.

use std::borrow::Cow;

use nd_text::{
    JsonWriter,
    fields::{
        Field, FieldFilter, FieldOptions, FieldSort, FieldSummary, FieldTransform, FieldType,
        FieldVisual, add_field,
    },
};

use crate::{
    cgroups::describe::Description,
    counters::{Counters, Cpu, DETAIL, NANOSECONDS},
    files::{FileKind, KINDS},
    process::Process,
};

/// A process, and what others know about it.
pub struct Row<'a> {
    pub process: &'a Process,
    pub app: &'a str,
    pub user: &'a str,
    pub user_group: &'a str,
    pub cgroup: Description<'a>,
    /// Seconds since it was asked for its part of shared memory.
    pub proportion_age: Option<u64>,
    /// Bytes.
    pub total_memory: u64,
    /// The most bytes of the arguments to show.
    pub arguments_most: usize,
}

pub enum Cell<'a> {
    Text(Cow<'a, str>),
    Null,
    Count(u64),
    /// One that is no number is written as null.
    Number(f64),
}

enum Shape {
    Text,
    /// A number that stands for something.
    Id,
    Bar {
        units: &'static str,
        decimals: usize,
        summary: FieldSummary,
        /// None: the largest value of the column.
        full: Option<f64>,
    },
    Seconds,
}

/// Some columns are only there when their values are.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Need {
    Nothing,
    Arguments,
    TotalMemory,
    Proportion,
}

type Value = for<'r> fn(&'r Row<'_>) -> Cell<'r>;

pub struct Column {
    pub key: &'static str,
    name: &'static str,
    shape: Shape,
    options: FieldOptions,
    /// The column that has the row which this one leads to.
    points_to: Option<&'static str>,
    need: Need,
    pub value: Value,
}

const PLAIN: FieldOptions = FieldOptions {
    unique_key: false,
    visible: false,
    sticky: false,
    full_width: false,
    wrap: false,
    dummy: false,
    expanded_filter: false,
};

const fn column(key: &'static str, name: &'static str, shape: Shape, value: Value) -> Column {
    Column {
        key,
        name,
        shape,
        options: PLAIN,
        points_to: None,
        need: Need::Nothing,
        value,
    }
}

const fn text(key: &'static str, name: &'static str, value: Value) -> Column {
    column(key, name, Shape::Text, value)
}

const fn id(key: &'static str, name: &'static str, value: Value) -> Column {
    column(key, name, Shape::Id, value)
}

const fn bar(key: &'static str, name: &'static str, units: &'static str, value: Value) -> Column {
    let shape = Shape::Bar {
        units,
        decimals: 2,
        summary: FieldSummary::Sum,
        full: None,
    };
    column(key, name, shape, value)
}

const fn count(key: &'static str, name: &'static str, units: &'static str, value: Value) -> Column {
    let shape = Shape::Bar {
        units,
        decimals: 0,
        summary: FieldSummary::Sum,
        full: None,
    };
    column(key, name, shape, value)
}

impl Column {
    const fn shown(mut self) -> Self {
        self.options.visible = true;
        self
    }
    const fn sticky(mut self) -> Self {
        self.options.sticky = true;
        self.shown()
    }
    const fn unique(mut self) -> Self {
        self.options.unique_key = true;
        self
    }
    const fn wide(mut self) -> Self {
        self.options.full_width = true;
        self
    }
    const fn points_to(mut self, key: &'static str) -> Self {
        self.points_to = Some(key);
        self
    }
    const fn needs(mut self, need: Need) -> Self {
        self.need = need;
        self
    }
    const fn summary(mut self, by: FieldSummary) -> Self {
        if let Shape::Bar { summary, .. } = &mut self.shape {
            *summary = by;
        }
        self
    }
    const fn full(mut self, value: f64) -> Self {
        if let Shape::Bar { full, .. } = &mut self.shape {
            *full = Some(value);
        }
        self
    }

    pub fn describe(&self, json: &mut JsonWriter, index: usize, largest: f64) {
        let field = Field {
            key: self.key,
            name: self.name,
            pointer_to: self.points_to,
            options: self.options,
            ..self.shape.field(largest)
        };
        add_field(json, index, &field);
    }
}

impl Shape {
    fn field(&self, largest: f64) -> Field<'static> {
        let bar = Field {
            kind: FieldType::BarWithInteger,
            visual: FieldVisual::Bar,
            transform: FieldTransform::Number,
            decimal_points: 2,
            max: Some(largest),
            sort: FieldSort {
                descending: true,
                fixed: false,
            },
            filter: FieldFilter::Range,
            ..Field::default()
        };
        let value = Field {
            visual: FieldVisual::Value,
            summary: FieldSummary::Count,
            filter: FieldFilter::Multiselect,
            ..Field::default()
        };
        match self {
            Self::Text => Field {
                kind: FieldType::String,
                transform: FieldTransform::None,
                ..value
            },
            Self::Id => Field {
                kind: FieldType::Integer,
                transform: FieldTransform::Number,
                ..value
            },
            Self::Bar {
                units,
                decimals,
                summary,
                full,
            } => Field {
                decimal_points: *decimals,
                units: Some(units),
                max: full.or(Some(largest)),
                summary: *summary,
                ..bar
            },
            Self::Seconds => Field {
                kind: FieldType::Duration,
                transform: FieldTransform::DurationSeconds,
                units: Some("seconds"),
                summary: FieldSummary::Max,
                ..bar
            },
        }
    }
}

/// The columns of an answer, in the order of the cells of a row.
pub fn shown(arguments: bool, total_memory: bool, proportion: bool) -> Vec<&'static Column> {
    let is_there = |column: &&Column| match column.need {
        Need::Nothing => true,
        Need::Arguments => arguments,
        Need::TotalMemory => total_memory,
        Need::Proportion => proportion,
    };
    COLUMNS.iter().filter(is_there).collect()
}

fn known(text: &str) -> Cell<'_> {
    if text.is_empty() {
        Cell::Null
    } else {
        Cell::Text(text.into())
    }
}

/// Percent of one processor.
fn cpu(row: &Row<'_>, nanoseconds: fn(&Counters) -> u64) -> Cell<'static> {
    let nanoseconds = nanoseconds(&row.process.rates);
    Cell::Number(nanoseconds as f64 * 100.0 / NANOSECONDS as f64)
}

fn all(cpu: &Cpu) -> u64 {
    cpu.user + cpu.system + cpu.guest
}

fn events(row: &Row<'_>, count: fn(&Counters) -> u64) -> Cell<'static> {
    Cell::Count(count(&row.process.rates) / DETAIL)
}

fn kib(row: &Row<'_>, bytes: fn(&Counters) -> u64) -> Cell<'static> {
    Cell::Count(bytes(&row.process.rates) / (1024 * DETAIL))
}

fn mib(bytes: u64) -> Cell<'static> {
    Cell::Number(bytes as f64 / (1024.0 * 1024.0))
}

/// A text of which something is missing ends with `…`.
fn cut(text: &[u8], most: usize) -> Cow<'_, str> {
    if text.len() <= most {
        return String::from_utf8_lossy(text);
    }
    // not in the middle of a character, whose further bytes begin with these bits
    let further = |end: &usize| text.get(*end).is_some_and(|byte| byte & 0xc0 == 0x80);
    let end = (most.saturating_sub(3)..=most)
        .rev()
        .find(|end| !further(end));
    let text = text.get(..end.unwrap_or(most)).unwrap_or_default();
    format!("{}\u{2026}", String::from_utf8_lossy(text)).into()
}

#[expect(clippy::indexing_slicing, reason = "it is done by the compiler")]
const fn open_files<const KIND: usize>() -> Column {
    let names = &KINDS[KIND];
    count(names.column, names.title, "fds", |r| {
        Cell::Count(r.process.descriptors.counts.of(KIND).into())
    })
}

/// The keys of the columns of open files.
#[expect(clippy::indexing_slicing, reason = "it is done by the compiler")]
pub const FILES: [&str; KINDS.len()] = {
    let mut keys = [""; KINDS.len()];
    let mut kind = 0;
    while kind < keys.len() {
        keys[kind] = KINDS[kind].column;
        kind += 1;
    }
    keys
};

static COLUMNS: [Column; 67] = [
    id("PID", "Process ID", |r| Cell::Count(r.process.id.into()))
        .sticky()
        .unique(),
    text("Cmd", "Process Name", |r| {
        Cell::Text(r.process.name().into())
    })
    .sticky(),
    text("CmdLine", "Command Line", |r| {
        let line = &r.process.identity.command_line;
        Cell::Text(if line.is_empty() {
            r.process.name().into()
        } else {
            cut(line, r.arguments_most)
        })
    })
    .needs(Need::Arguments),
    id("PPID", "Parent Process ID", |r| {
        Cell::Count(r.process.parent_id.into())
    })
    .points_to("PID"),
    text("Category", "Category (apps_groups.conf)", |r| {
        Cell::Text(r.app.into())
    })
    .sticky(),
    text("User", "User Owner", |r| Cell::Text(r.user.into())).shown(),
    id("Uid", "User ID", |r| Cell::Count(r.process.user.into())),
    text("Group", "Group Owner", |r| Cell::Text(r.user_group.into())),
    id("Gid", "Group ID", |r| {
        Cell::Count(r.process.user_group.into())
    }),
    text("CgroupStatus", "Cgroup Status", |r| known(r.cgroup.status)),
    text("CgroupPath", "Cgroup Path", |r| known(r.cgroup.path)).wide(),
    text("CgroupName", "Cgroup Name", |r| known(r.cgroup.name)),
    text("ContainerName", "Container / Service Name", |r| {
        known(r.cgroup.called)
    })
    .shown(),
    text("Orchestrator", "Orchestrator", |r| {
        known(r.cgroup.rules.orchestrator)
    })
    .shown(),
    text("K8sPodName", "Kubernetes Pod", |r| {
        known(r.cgroup.rules.pod)
    }),
    text("K8sNamespace", "Kubernetes Namespace", |r| {
        known(r.cgroup.rules.namespace)
    }),
    text("K8sWorkload", "Kubernetes Workload", |r| {
        known(r.cgroup.rules.workload)
    }),
    text("DockerContainerName", "Container Name", |r| {
        known(r.cgroup.rules.container)
    }),
    text("DockerImage", "Container Image", |r| {
        known(r.cgroup.rules.image)
    })
    .wide(),
    text("SystemdUnitName", "Systemd Unit", |r| {
        known(r.cgroup.rules.unit)
    }),
    text("SystemdUnitKind", "Systemd Unit Kind", |r| {
        known(r.cgroup.rules.unit_kind)
    }),
    text("ActorKind", "Actor Kind", |r| {
        known(r.cgroup.rules.actor_kind)
    }),
    text("ActorType", "Actor Type", |r| {
        known(r.cgroup.rules.actor_type)
    }),
    bar("CPU", "Total CPU Time (100% = 1 core)", "%", |r| {
        cpu(r, |c| all(&c.own.cpu) + all(&c.children.cpu))
    })
    .shown(),
    bar("UserCPU", "User CPU time (100% = 1 core)", "%", |r| {
        cpu(r, |c| c.own.cpu.user)
    }),
    bar("SysCPU", "System CPU Time (100% = 1 core)", "%", |r| {
        cpu(r, |c| c.own.cpu.system)
    }),
    bar("GuestCPU", "Guest CPU Time (100% = 1 core)", "%", |r| {
        cpu(r, |c| c.own.cpu.guest)
    }),
    bar(
        "CUserCPU",
        "Children User CPU Time (100% = 1 core)",
        "%",
        |r| cpu(r, |c| c.children.cpu.user),
    ),
    bar(
        "CSysCPU",
        "Children System CPU Time (100% = 1 core)",
        "%",
        |r| cpu(r, |c| c.children.cpu.system),
    ),
    bar(
        "CGuestCPU",
        "Children Guest CPU Time (100% = 1 core)",
        "%",
        |r| cpu(r, |c| c.children.cpu.guest),
    ),
    bar(
        "vCtxSwitch",
        "Voluntary Context Switches",
        "switches/s",
        |r| events(r, |c| c.switches.voluntary),
    ),
    bar(
        "iCtxSwitch",
        "Involuntary Context Switches",
        "switches/s",
        |r| events(r, |c| c.switches.involuntary),
    ),
    bar("Memory", "Memory Percentage", "%", |r| {
        Cell::Number(r.process.memory.resident as f64 * 100.0 / r.total_memory as f64)
    })
    .full(100.0)
    .shown()
    .needs(Need::TotalMemory),
    bar("Resident", "Resident Set Size", "MiB", |r| {
        mib(r.process.memory.resident)
    })
    .shown(),
    bar("Estimated", "Estimated Memory Usage", "MiB", |r| {
        mib(r.process.proportion.estimate(r.process.memory.resident))
    })
    .shown()
    .needs(Need::Proportion),
    bar("Pss", "Proportional Set Size", "MiB", |r| {
        mib(r.process.proportion.bytes)
    })
    .needs(Need::Proportion),
    bar("PssAge", "Time since last smaps sample", "s", |r| {
        Cell::Number(r.proportion_age.map_or(f64::NAN, |age| age as f64))
    })
    .summary(FieldSummary::Max)
    .needs(Need::Proportion),
    bar("SharedRatio", "Shared Memory Ratio", "%", |r| {
        Cell::Number(r.process.proportion.ratio.unwrap_or(1.0) * 100.0)
    })
    .summary(FieldSummary::Mean)
    .needs(Need::Proportion),
    bar("Shared", "Shared Pages", "MiB", |r| {
        mib(r.process.memory.shared)
    })
    .shown(),
    bar("Virtual", "Virtual Memory Size", "MiB", |r| {
        mib(r.process.memory.virtual_size)
    })
    .shown(),
    bar("Swap", "Swap Memory", "MiB", |r| mib(r.process.memory.swap)),
    bar("PReads", "Physical I/O Reads", "KiB/s", |r| {
        kib(r, |c| c.io.physical_read)
    })
    .shown(),
    bar("PWrites", "Physical I/O Writes", "KiB/s", |r| {
        kib(r, |c| c.io.physical_written)
    })
    .shown(),
    bar("LReads", "Logical I/O Reads", "KiB/s", |r| {
        kib(r, |c| c.io.logical_read)
    }),
    bar("LWrites", "Logical I/O Writes", "KiB/s", |r| {
        kib(r, |c| c.io.logical_written)
    }),
    bar("ROps", "I/O Read Operations", "ops/s", |r| {
        events(r, |c| c.io.read_calls)
    }),
    bar("WOps", "I/O Write Operations", "ops/s", |r| {
        events(r, |c| c.io.write_calls)
    }),
    bar("MinFlt", "Minor Page Faults/s", "pgflts/s", |r| {
        events(r, |c| c.own.faults.minor)
    }),
    bar("MajFlt", "Major Page Faults/s", "pgflts/s", |r| {
        events(r, |c| c.own.faults.major)
    }),
    bar("CMinFlt", "Children Minor Page Faults/s", "pgflts/s", |r| {
        events(r, |c| c.children.faults.minor)
    }),
    bar("CMajFlt", "Children Major Page Faults/s", "pgflts/s", |r| {
        events(r, |c| c.children.faults.major)
    }),
    bar("TMinFlt", "Total Minor Page Faults/s", "pgflts/s", |r| {
        events(r, |c| c.own.faults.minor + c.children.faults.minor)
    }),
    bar("TMajFlt", "Total Major Page Faults/s", "pgflts/s", |r| {
        events(r, |c| c.own.faults.major + c.children.faults.major)
    }),
    bar(
        "FDsLimitPercent",
        "Percentage of Open Descriptors vs Limits",
        "%",
        |r| Cell::Number(r.process.files_limit.percent),
    )
    .summary(FieldSummary::Max),
    count("FDs", "All Open File Descriptors", "fds", |r| {
        Cell::Count(r.process.descriptors.counts.sum())
    }),
    open_files::<{ FileKind::File as usize }>(),
    open_files::<{ FileKind::Pipe as usize }>(),
    open_files::<{ FileKind::Socket as usize }>(),
    open_files::<{ FileKind::Inotify as usize }>(),
    open_files::<{ FileKind::Event as usize }>(),
    open_files::<{ FileKind::Timer as usize }>(),
    open_files::<{ FileKind::Signal as usize }>(),
    open_files::<{ FileKind::EventPoll as usize }>(),
    open_files::<{ FileKind::Other as usize }>(),
    count("Processes", "Processes", "processes", |_| Cell::Count(1)),
    count("Threads", "Threads", "threads", |r| {
        Cell::Count(r.process.threads)
    }),
    column("Uptime", "Uptime in seconds", Shape::Seconds, |r| {
        Cell::Count(r.process.uptime)
    })
    .shown(),
];
