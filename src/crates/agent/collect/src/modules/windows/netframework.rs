// SPDX-License-Identifier: GPL-3.0-or-later
//! The programs of the .NET Framework: the eight objects `.NET CLR ...`. Each has an instance for each process, named
//! after the program; processes of one program have one name, and the user sees them added up.

use indexmap::IndexMap;
use nd_collect_framework::perf::{Object, Query, Reader, Row};

use super::{Collector, Env, ModuleDef, summed::Sum, windows_module};
use crate::{ChartDef, Charts, Cx, Device, Devices, Dim, Failure, Instance, Module, Table, dim};

pub(super) const MODULE: ModuleDef = windows_module::<NetFramework>("PerflibNetFramework");

/// Where `.NET CLR Memory` is in [`OBJECTS`]: it alone knows the ids of the processes.
const MEMORY: usize = 4;

static OBJECTS: [Object; 8] = [
    Object {
        name: ".NET CLR Exceptions",
        counters: &[
            "# of Exceps Thrown / sec",
            "# of Filters / sec",
            "# of Finallys / sec",
            "Throw To Catch Depth / sec",
        ],
    },
    Object {
        name: ".NET CLR Interop",
        counters: &["# of CCWs", "# of marshalling", "# of Stubs"],
    },
    Object {
        name: ".NET CLR Jit",
        counters: &[
            "# of Methods Jitted",
            "% Time in Jit",
            "Standard Jit Failures",
            "# of IL Bytes Jitted",
        ],
    },
    Object {
        name: ".NET CLR Loading",
        counters: &[
            "Bytes in Loader Heap",
            "Current appdomains",
            "Current Assemblies",
            "Current Classes Loaded",
            "Rate of appdomains",
            "Total appdomains unloaded",
            "Total Assemblies",
            "Total Classes Loaded",
            "Total # of Load Failures",
        ],
    },
    Object {
        name: ".NET CLR Memory",
        counters: &[
            "Allocated Bytes/sec",
            "Finalization Survivors",
            "Gen 0 heap size",
            "Gen 1 heap size",
            "Gen 2 heap size",
            "Large Object Heap size",
            "Gen 0 Promoted Bytes/Sec",
            "Gen 1 Promoted Bytes/Sec",
            "# GC Handles",
            "# Gen 0 Collections",
            "# Gen 1 Collections",
            "# Gen 2 Collections",
            "# Induced GC",
            "# of Pinned Objects",
            "# of Sink Blocks in use",
            "# Total committed Bytes",
            "# Total reserved Bytes",
            "% Time in GC",
            "Process ID",
        ],
    },
    Object {
        name: ".NET CLR Remoting",
        counters: &[
            "Channels",
            "Context-Bound Classes Loaded",
            "Context-Bound Objects Alloc / sec",
            "Context Proxies",
            "Contexts",
            "Total Remote Calls",
        ],
    },
    Object {
        name: ".NET CLR Security",
        counters: &[
            "# Link Time Checks",
            "% Time in RT checks",
            "Stack Walk Depth",
            "Total Runtime Checks",
        ],
    },
    Object {
        name: ".NET CLR LocksAndThreads",
        counters: &[
            "Current Queue Length",
            "Queue Length / sec",
            "# of current logical Threads",
            "# of current physical Threads",
            "# of current recognized threads",
            "# of total recognized threads",
            "Total # of Contentions",
        ],
    },
];

const fn chart(
    id: &'static str,
    context: &'static str,
    family: &'static str,
    title: &'static str,
    units: &'static str,
    priority: i32,
    dims: &'static [Dim<Sum>],
) -> ChartDef<Sum> {
    ChartDef {
        type_id: "netframework",
        id,
        context,
        family,
        title,
        units,
        priority,
        dims,
        ..ChartDef::LINE
    }
}

static EXCEPTIONS: [ChartDef<Sum>; 4] = [
    chart(
        "{}_clrexception_thrown",
        "netframework.clrexception_thrown",
        "exceptions",
        "Thrown exceptions",
        "exceptions/s",
        21036,
        &[dim("exceptions").incremental(|s: &Sum| s.grown("# of Exceps Thrown / sec"))],
    ),
    chart(
        "{}_clrexception_filters",
        "netframework.clrexception_filters",
        "exceptions",
        "Thrown exceptions filters",
        "filters/s",
        21037,
        &[dim("filters").incremental(|s: &Sum| s.grown("# of Filters / sec"))],
    ),
    chart(
        "{}_clrexception_finallys",
        "netframework.clrexception_finallys",
        "exceptions",
        "Executed finally blocks",
        "finallys/s",
        21038,
        &[dim("finallys").incremental(|s: &Sum| s.grown("# of Finallys / sec"))],
    ),
    chart(
        "{}_clrexception_throw_to_catch_depth",
        "netframework.clrexception_throw_to_catch_depth",
        "exceptions",
        "Traversed stack frames",
        "stack_frames/s",
        21039,
        &[dim("traversed").incremental(|s: &Sum| s.grown("Throw To Catch Depth / sec"))],
    ),
];

static INTEROP: [ChartDef<Sum>; 3] = [
    chart(
        "{}_clrinterop_com_callable_wrappers",
        "netframework.clrinterop_com_callable_wrappers",
        "interop",
        "COM callable wrappers (CCW)",
        "ccw",
        21040,
        &[dim("com_callable_wrappers").absolute(|s: &Sum| s.sum("# of CCWs"))],
    ),
    chart(
        "{}_clrinterop_interop_marshalling",
        "netframework.clrinterop_interop_marshallings",
        "interop",
        "Arguments and return values marshallings",
        "marshallings/s",
        21041,
        &[dim("marshallings").incremental(|s: &Sum| s.grown("# of marshalling"))],
    ),
    chart(
        "{}_clrinterop_interop_stubs_created",
        "netframework.clrinterop_interop_stubs_created",
        "interop",
        "Created stubs",
        "stubs",
        21042,
        &[dim("created").absolute(|s: &Sum| s.sum("# of Stubs"))],
    ),
];

static JIT: [ChartDef<Sum>; 4] = [
    chart(
        "{}_clrjit_methods",
        "netframework.clrjit_methods",
        "jit",
        "JIT-compiled methods",
        "methods/s",
        21043,
        &[dim("jit-compiled").incremental(|s: &Sum| s.grown("# of Methods Jitted"))],
    ),
    chart(
        "{}_clrjit_time",
        "netframework.clrjit_time",
        "jit",
        "Time spent in JIT compilation",
        "percentage",
        21044,
        &[dim("time")
            .scale(1, 10_000)
            .absolute(|s: &Sum| s.fraction("% Time in Jit", 10_000.0))],
    ),
    chart(
        "{}_clrjit_standard_failures",
        "netframework.clrjit_standard_failures",
        "jit",
        "JIT compiler failures",
        "failures",
        21045,
        &[dim("failures").absolute(|s: &Sum| s.sum("Standard Jit Failures"))],
    ),
    chart(
        "{}_clrjit_il_bytes",
        "netframework.clrjit_il_bytes",
        "jit",
        "Compiled Microsoft intermediate language (MSIL) bytes",
        "bytes/s",
        21046,
        &[dim("compiled_msil").incremental(|s: &Sum| s.grown("# of IL Bytes Jitted"))],
    ),
];

static LOADING: [ChartDef<Sum>; 9] = [
    chart(
        "{}_clrloading_loader_heap_size",
        "netframework.clrloading_loader_heap_size",
        "loading",
        "Memory committed by class loader",
        "bytes",
        21047,
        &[dim("committed").absolute(|s: &Sum| s.sum("Bytes in Loader Heap"))],
    ),
    chart(
        "{}_clrloading_current_appdomains",
        "netframework.clrloading_current_appdomains",
        "loading",
        "Current application domains",
        "domains",
        21048,
        &[dim("current").absolute(|s: &Sum| s.sum("Current appdomains"))],
    ),
    chart(
        "{}_clrloading_current_assemblies",
        "netframework.clrloading_current_assemblies",
        "loading",
        "Current loaded assemblies",
        "assemblies",
        21049,
        &[dim("current").absolute(|s: &Sum| s.sum("Current Assemblies"))],
    ),
    chart(
        "{}_clrloading_current_classes_loaded",
        "netframework.clrloading_current_classes_loaded",
        "loading",
        "Current loaded classes",
        "classes",
        21050,
        &[dim("current").absolute(|s: &Sum| s.sum("Current Classes Loaded"))],
    ),
    chart(
        "{}_clrloading_appdomains_loaded",
        "netframework.clrloading_appdomains_loaded",
        "loading",
        "Loaded application domains",
        "domain/s",
        21051,
        &[dim("loaded").incremental(|s: &Sum| s.grown("Rate of appdomains"))],
    ),
    chart(
        "{}_clrloading_appdomains_unloaded",
        "netframework.clrloading_appdomains_unloaded",
        "loading",
        "Unloaded application domains",
        "domain/s",
        21052,
        &[dim("unloaded").incremental(|s: &Sum| s.grown("Total appdomains unloaded"))],
    ),
    chart(
        "{}_clrloading_assemblies_loaded",
        "netframework.clrloading_assemblies_loaded",
        "loading",
        "Loaded assemblies",
        "assemblies/s",
        21053,
        &[dim("loaded").incremental(|s: &Sum| s.grown("Total Assemblies"))],
    ),
    chart(
        "{}_clrloading_classes_loaded",
        "netframework.clrloading_classes_loaded",
        "loading",
        "Loaded classes in all assemblies",
        "classes/s",
        21054,
        &[dim("loaded").incremental(|s: &Sum| s.grown("Total Classes Loaded"))],
    ),
    chart(
        "{}_clrloading_class_load_failure",
        "netframework.clrloading_class_load_failures",
        "loading",
        "Class load failures",
        "failures",
        21055,
        &[dim("class_load").absolute(|s: &Sum| s.sum("Total # of Load Failures"))],
    ),
];

static MEMORY_CHARTS: [ChartDef<Sum>; 12] = [
    chart(
        "{}_clrmemory_allocated_bytes",
        "netframework.clrmemory_allocated_bytes",
        "memory",
        "Allocated bytes on the GC heap",
        "bytes/s",
        21056,
        &[dim("allocated").incremental(|s: &Sum| s.grown("Allocated Bytes/sec"))],
    ),
    chart(
        "{}_clrmemory_finalization_survivors",
        "netframework.clrmemory_finalization_survivors",
        "memory",
        "Finalization survivors",
        "objects",
        21057,
        &[dim("survivors").absolute(|s: &Sum| s.sum("Finalization Survivors"))],
    ),
    chart(
        "{}_clrmemory_heap_size",
        "netframework.clrmemory_heap_size",
        "memory",
        "Heap sizes by generation and Gen 0 allocation budget",
        "bytes",
        21058,
        &[
            dim("gen0")
                .named("gen0_budget")
                .absolute(|s: &Sum| s.sum("Gen 0 heap size")),
            dim("gen1").absolute(|s: &Sum| s.sum("Gen 1 heap size")),
            dim("gen2").absolute(|s: &Sum| s.sum("Gen 2 heap size")),
            dim("loh").absolute(|s: &Sum| s.sum("Large Object Heap size")),
        ],
    ),
    chart(
        "{}_clrmemory_promoted_bytes",
        "netframework.clrmemory_promoted_bytes",
        "memory",
        "Promoted bytes by generation",
        "bytes/s",
        21059,
        &[
            dim("gen0").incremental(|s: &Sum| s.grown("Gen 0 Promoted Bytes/Sec")),
            dim("gen1").incremental(|s: &Sum| s.grown("Gen 1 Promoted Bytes/Sec")),
        ],
    ),
    chart(
        "{}_clrmemory_gc_handles",
        "netframework.clrmemory_gc_handles",
        "memory",
        "GC handles in use",
        "handles",
        21060,
        &[dim("handles").absolute(|s: &Sum| s.sum("# GC Handles"))],
    ),
    chart(
        "{}_clrmemory_collections",
        "netframework.clrmemory_collections",
        "memory",
        "Garbage collections by generation",
        "collections/s",
        21061,
        &[
            dim("gen0").incremental(|s: &Sum| s.grown("# Gen 0 Collections")),
            dim("gen1").incremental(|s: &Sum| s.grown("# Gen 1 Collections")),
            dim("gen2").incremental(|s: &Sum| s.grown("# Gen 2 Collections")),
        ],
    ),
    chart(
        "{}_clrmemory_induced_gc",
        "netframework.clrmemory_induced_gc",
        "memory",
        "Induced garbage collections",
        "collections/s",
        21062,
        &[dim("induced").incremental(|s: &Sum| s.grown("# Induced GC"))],
    ),
    chart(
        "{}_clrmemory_pinned_objects",
        "netframework.clrmemory_pinned_objects",
        "memory",
        "Pinned objects",
        "objects",
        21063,
        &[dim("pinned").absolute(|s: &Sum| s.sum("# of Pinned Objects"))],
    ),
    chart(
        "{}_clrmemory_sink_blocks_in_use",
        "netframework.clrmemory_sink_blocks_in_use",
        "memory",
        "Sink blocks in use",
        "blocks",
        21064,
        &[dim("in_use").absolute(|s: &Sum| s.sum("# of Sink Blocks in use"))],
    ),
    chart(
        "{}_clrmemory_committed_bytes",
        "netframework.clrmemory_committed_bytes",
        "memory",
        "Committed GC virtual memory",
        "bytes",
        21065,
        &[dim("committed").absolute(|s: &Sum| s.sum("# Total committed Bytes"))],
    ),
    chart(
        "{}_clrmemory_reserved_bytes",
        "netframework.clrmemory_reserved_bytes",
        "memory",
        "Reserved GC virtual memory",
        "bytes",
        21066,
        &[dim("reserved").absolute(|s: &Sum| s.sum("# Total reserved Bytes"))],
    ),
    chart(
        "{}_clrmemory_gc_time",
        "netframework.clrmemory_gc_time",
        "memory",
        "Time spent in garbage collection",
        "percentage",
        21067,
        &[dim("time")
            .scale(1, 10_000)
            .absolute(|s: &Sum| s.fraction("% Time in GC", 10_000.0))],
    ),
];

static REMOTING: [ChartDef<Sum>; 6] = [
    chart(
        "{}_clrremoting_channels",
        "netframework.clrremoting_channels",
        "remoting",
        "Registered channels",
        "channels/s",
        21068,
        &[dim("registered").incremental(|s: &Sum| s.grown("Channels"))],
    ),
    chart(
        "{}_clrremoting_context_bound_classes_loaded",
        "netframework.clrremoting_context_bound_classes_loaded",
        "remoting",
        "Loaded context-bound classes",
        "classes",
        21069,
        &[dim("loaded").absolute(|s: &Sum| s.sum("Context-Bound Classes Loaded"))],
    ),
    chart(
        "{}_clrremoting_context_bound_objects",
        "netframework.clrremoting_context_bound_objects",
        "remoting",
        "Allocated context-bound objects",
        "objects/s",
        21070,
        &[dim("allocated").incremental(|s: &Sum| s.grown("Context-Bound Objects Alloc / sec"))],
    ),
    chart(
        "{}_clrremoting_context_proxies",
        "netframework.clrremoting_context_proxies",
        "remoting",
        "Remoting proxy objects",
        "objects/s",
        21071,
        &[dim("objects").incremental(|s: &Sum| s.grown("Context Proxies"))],
    ),
    chart(
        "{}_clrremoting_contexts",
        "netframework.clrremoting_contexts",
        "remoting",
        "Total of remoting contexts",
        "contexts",
        21072,
        &[dim("contexts").absolute(|s: &Sum| s.sum("Contexts"))],
    ),
    chart(
        "{}_clrremoting_calls",
        "netframework.clrremoting_remote_calls",
        "remoting",
        "Remote Procedure Calls (RPC) invoked",
        "calls/s",
        21073,
        &[dim("calls").incremental(|s: &Sum| s.grown("Total Remote Calls"))],
    ),
];

static SECURITY: [ChartDef<Sum>; 4] = [
    chart(
        "{}_clrsecurity_link_time_checks",
        "netframework.clrsecurity_link_time_checks",
        "security",
        "Link-time code access security checks",
        "checks/s",
        21074,
        &[dim("linktime").incremental(|s: &Sum| s.grown("# Link Time Checks"))],
    ),
    chart(
        "{}_clrsecurity_checks_time",
        "netframework.clrsecurity_checks_time",
        "security",
        "Time spent performing runtime code access security checks.",
        "percentage",
        21075,
        &[dim("time")
            .scale(1, 10_000)
            .absolute(|s: &Sum| s.fraction("% Time in RT checks", 10_000.0))],
    ),
    chart(
        "{}_clrsecurity_stack_walk_depth",
        "netframework.clrsecurity_stack_walk_depth",
        "security",
        "Depth of the stack",
        "depth",
        21076,
        &[dim("stack").absolute(|s: &Sum| s.largest("Stack Walk Depth"))],
    ),
    chart(
        "{}_clrsecurity_runtime_checks",
        "netframework.clrsecurity_runtime_checks",
        "security",
        "Runtime code access security checks performed",
        "checks/s",
        21077,
        &[dim("runtime").incremental(|s: &Sum| s.grown("Total Runtime Checks"))],
    ),
];

static LOCKS_AND_THREADS: [ChartDef<Sum>; 7] = [
    chart(
        "{}_clrlocksandthreads_current_queue_length",
        "netframework.clrlocksandthreads_current_queue_length",
        "locks threads",
        "Current managed lock waiters",
        "threads",
        21078,
        &[dim("threads").absolute(|s: &Sum| s.sum("Current Queue Length"))],
    ),
    chart(
        "{}_clrlocksandthreads_queue_length",
        "netframework.clrlocksandthreads_queue_length",
        "locks threads",
        "Threads waited to acquire a managed lock",
        "threads/s",
        21079,
        &[dim("threads").incremental(|s: &Sum| s.grown("Queue Length / sec"))],
    ),
    chart(
        "{}_clrlocksandthreads_current_logical_threads",
        "netframework.clrlocksandthreads_current_logical_threads",
        "locks threads",
        "Logical threads",
        "threads",
        21080,
        &[dim("logical").absolute(|s: &Sum| s.sum("# of current logical Threads"))],
    ),
    chart(
        "{}_clrlocksandthreads_current_physical_threads",
        "netframework.clrlocksandthreads_current_physical_threads",
        "locks threads",
        "Physical threads",
        "threads",
        21081,
        &[dim("physical").absolute(|s: &Sum| s.sum("# of current physical Threads"))],
    ),
    chart(
        "{}_clrlocksandthreads_current_recognized_threads",
        "netframework.clrlocksandthreads_current_recognized_threads",
        "locks threads",
        "Current recognized threads",
        "threads",
        21082,
        &[dim("threads").absolute(|s: &Sum| s.sum("# of current recognized threads"))],
    ),
    chart(
        "{}_clrlocksandthreads_recognized_threads",
        "netframework.clrlocksandthreads_recognized_threads",
        "locks threads",
        "Threads recognized by the runtime",
        "threads/s",
        21083,
        &[dim("threads").incremental(|s: &Sum| s.grown("# of total recognized threads"))],
    ),
    chart(
        "{}_clrlocksandthreads_contentions",
        "netframework.clrlocksandthreads_contentions",
        "locks threads",
        "Fails to acquire a managed lock",
        "contentions/s",
        21084,
        &[dim("contentions").incremental(|s: &Sum| s.grown("Total # of Contentions"))],
    ),
];

/// In the order of [`OBJECTS`].
static TABLES: [&[ChartDef<Sum>]; 8] = [
    &EXCEPTIONS,
    &INTEROP,
    &JIT,
    &LOADING,
    &MEMORY_CHARTS,
    &REMOTING,
    &SECURITY,
    &LOCKS_AND_THREADS,
];

/// One object of one program.
struct Part {
    /// How many processes it had at the read before.
    processes: usize,
    sum: Sum,
    charts: Charts<Sum>,
}

struct Program {
    name: String,
    /// The ids of its processes, in order.
    pids: Vec<u64>,
    /// The id that the charts of memory have as a label.
    labelled: Option<u64>,
    parts: Vec<Part>,
}

impl Device for Program {
    fn gone(&mut self) {
        for part in &mut self.parts {
            part.charts.obsolete();
        }
    }
}

fn instance(name: &str, pid: Option<u64>) -> Instance {
    let instance = Instance::new(name).sanitized().label("process", name);
    match pid {
        Some(pid) => instance.label("process_id", pid.to_string()),
        None => instance,
    }
}

impl Program {
    fn new(name: &str, tables: &[Table<Sum>]) -> Self {
        let part = |(object, table): (&'static Object, &Table<Sum>)| Part {
            processes: 0,
            sum: Sum::new(object),
            charts: table.charts(instance(name, None)),
        };
        Self {
            name: name.into(),
            pids: Vec::new(),
            labelled: None,
            parts: OBJECTS.iter().zip(tables).map(part).collect(),
        }
    }

    /// The rows of this read, for each object.
    fn update(&mut self, cx: &Cx<'_>, rows: &[Vec<&Row>; 8]) {
        let memory = &rows[MEMORY];
        let ids = memory
            .iter()
            .map(|row| row.sample("Process ID").map(|id| id.value));
        let ids: Option<Vec<u64>> = ids.collect();
        // another process under the same name is not the one that the totals were counted from
        let mut others = false;
        if let Some(mut ids) = ids.filter(|ids| !ids.is_empty()) {
            ids.sort_unstable();
            others = !self.pids.is_empty() && self.pids != ids;
            self.pids = ids;
        }
        // the label says which process it is, so there is none for several
        let label = match self.pids[..] {
            [only] if memory.len() == 1 => Some(only),
            _ => None,
        };
        if label != self.labelled && !memory.is_empty() {
            self.labelled = label;
            if let Some(part) = self.parts.get_mut(MEMORY) {
                part.charts.set_instance(instance(&self.name, label));
            }
        }

        for (part, rows) in self.parts.iter_mut().zip(rows) {
            // without the object, or the program in it, the charts get a gap
            if rows.is_empty() {
                continue;
            }
            let changed = part.processes != 0 && part.processes != rows.len();
            part.processes = rows.len();
            let hold = changed || others;
            if hold {
                part.charts.restart_rates();
            }
            part.sum.add(rows, hold);
            part.charts.update(cx, &part.sum);
        }
    }
}

struct NetFramework {
    query: Query,
    readers: Vec<Reader>,
    tables: Vec<Table<Sum>>,
    programs: Devices<String, Program>,
}

impl Collector for NetFramework {
    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        let objects: Vec<&Object> = OBJECTS.iter().collect();
        Ok(Box::new(Self {
            query: env.shared().perflib.query(&objects),
            readers: OBJECTS.iter().map(Reader::new).collect(),
            tables: TABLES.iter().map(|defs| env.table(defs)).collect(),
            programs: Devices::default(),
        }))
    }
}

impl Module for NetFramework {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let snapshot = self.query.read(cx.tick.uptime)?;
        let mut names: IndexMap<&str, [Vec<&Row>; 8]> = IndexMap::new();
        let mut any = false;
        for (at, reader) in self.readers.iter_mut().enumerate() {
            let Some(rows) = reader.read(&snapshot)? else {
                continue;
            };
            any = true;
            let processes = rows
                .iter()
                .filter(|row| !row.name().eq_ignore_ascii_case("_Global_"));
            for row in processes {
                if let Some(of) = names.entry(row.name()).or_default().get_mut(at) {
                    of.push(row);
                }
            }
        }
        if !any {
            return Ok(());
        }
        let tables = &self.tables;
        self.programs.scan(|programs| {
            for (name, rows) in &names {
                let program = programs.visit(*name, || Program::new(name, tables));
                program.update(cx, rows);
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests;
