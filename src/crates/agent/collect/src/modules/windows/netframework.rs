// SPDX-License-Identifier: GPL-3.0-or-later
//! The programs of the .NET Framework: the eight objects `.NET CLR ...`. Each has an instance for each process, named
//! after the program; processes of one program have one name, and the user sees them added up.

use indexmap::IndexMap;
use nd_collect_framework::perf::{Object, Query, Reader, Row};

use super::{Collector, Env, ModuleDef, summed::Sum, windows_module};
use crate::{ChartDef, Charts, Cx, Device, Devices, Failure, Instance, Module, Table, dim};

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

const CHART: ChartDef<Sum> = ChartDef {
    type_id: "netframework",
    ..ChartDef::LINE
};

static EXCEPTIONS: [ChartDef<Sum>; 4] = [
    ChartDef {
        id: "{}_clrexception_thrown",
        context: "netframework.clrexception_thrown",
        family: "exceptions",
        title: "Thrown exceptions",
        units: "exceptions/s",
        priority: 21036,
        dims: &[dim("exceptions").incremental(|s: &Sum| s.grown("# of Exceps Thrown / sec"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrexception_filters",
        context: "netframework.clrexception_filters",
        family: "exceptions",
        title: "Thrown exceptions filters",
        units: "filters/s",
        priority: 21037,
        dims: &[dim("filters").incremental(|s: &Sum| s.grown("# of Filters / sec"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrexception_finallys",
        context: "netframework.clrexception_finallys",
        family: "exceptions",
        title: "Executed finally blocks",
        units: "finallys/s",
        priority: 21038,
        dims: &[dim("finallys").incremental(|s: &Sum| s.grown("# of Finallys / sec"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrexception_throw_to_catch_depth",
        context: "netframework.clrexception_throw_to_catch_depth",
        family: "exceptions",
        title: "Traversed stack frames",
        units: "stack_frames/s",
        priority: 21039,
        dims: &[dim("traversed").incremental(|s: &Sum| s.grown("Throw To Catch Depth / sec"))],
        ..CHART
    },
];

static INTEROP: [ChartDef<Sum>; 3] = [
    ChartDef {
        id: "{}_clrinterop_com_callable_wrappers",
        context: "netframework.clrinterop_com_callable_wrappers",
        family: "interop",
        title: "COM callable wrappers (CCW)",
        units: "ccw",
        priority: 21040,
        dims: &[dim("com_callable_wrappers").absolute(|s: &Sum| s.sum("# of CCWs"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrinterop_interop_marshalling",
        context: "netframework.clrinterop_interop_marshallings",
        family: "interop",
        title: "Arguments and return values marshallings",
        units: "marshallings/s",
        priority: 21041,
        dims: &[dim("marshallings").incremental(|s: &Sum| s.grown("# of marshalling"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrinterop_interop_stubs_created",
        context: "netframework.clrinterop_interop_stubs_created",
        family: "interop",
        title: "Created stubs",
        units: "stubs",
        priority: 21042,
        dims: &[dim("created").absolute(|s: &Sum| s.sum("# of Stubs"))],
        ..CHART
    },
];

static JIT: [ChartDef<Sum>; 4] = [
    ChartDef {
        id: "{}_clrjit_methods",
        context: "netframework.clrjit_methods",
        family: "jit",
        title: "JIT-compiled methods",
        units: "methods/s",
        priority: 21043,
        dims: &[dim("jit-compiled").incremental(|s: &Sum| s.grown("# of Methods Jitted"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrjit_time",
        context: "netframework.clrjit_time",
        family: "jit",
        title: "Time spent in JIT compilation",
        units: "percentage",
        priority: 21044,
        dims: &[dim("time")
            .scale(1, 10_000)
            .absolute(|s: &Sum| s.fraction("% Time in Jit", 10_000.0))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrjit_standard_failures",
        context: "netframework.clrjit_standard_failures",
        family: "jit",
        title: "JIT compiler failures",
        units: "failures",
        priority: 21045,
        dims: &[dim("failures").absolute(|s: &Sum| s.sum("Standard Jit Failures"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrjit_il_bytes",
        context: "netframework.clrjit_il_bytes",
        family: "jit",
        title: "Compiled Microsoft intermediate language (MSIL) bytes",
        units: "bytes/s",
        priority: 21046,
        dims: &[dim("compiled_msil").incremental(|s: &Sum| s.grown("# of IL Bytes Jitted"))],
        ..CHART
    },
];

static LOADING: [ChartDef<Sum>; 9] = [
    ChartDef {
        id: "{}_clrloading_loader_heap_size",
        context: "netframework.clrloading_loader_heap_size",
        family: "loading",
        title: "Memory committed by class loader",
        units: "bytes",
        priority: 21047,
        dims: &[dim("committed").absolute(|s: &Sum| s.sum("Bytes in Loader Heap"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrloading_current_appdomains",
        context: "netframework.clrloading_current_appdomains",
        family: "loading",
        title: "Current application domains",
        units: "domains",
        priority: 21048,
        dims: &[dim("current").absolute(|s: &Sum| s.sum("Current appdomains"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrloading_current_assemblies",
        context: "netframework.clrloading_current_assemblies",
        family: "loading",
        title: "Current loaded assemblies",
        units: "assemblies",
        priority: 21049,
        dims: &[dim("current").absolute(|s: &Sum| s.sum("Current Assemblies"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrloading_current_classes_loaded",
        context: "netframework.clrloading_current_classes_loaded",
        family: "loading",
        title: "Current loaded classes",
        units: "classes",
        priority: 21050,
        dims: &[dim("current").absolute(|s: &Sum| s.sum("Current Classes Loaded"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrloading_appdomains_loaded",
        context: "netframework.clrloading_appdomains_loaded",
        family: "loading",
        title: "Loaded application domains",
        units: "domain/s",
        priority: 21051,
        dims: &[dim("loaded").incremental(|s: &Sum| s.grown("Rate of appdomains"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrloading_appdomains_unloaded",
        context: "netframework.clrloading_appdomains_unloaded",
        family: "loading",
        title: "Unloaded application domains",
        units: "domain/s",
        priority: 21052,
        dims: &[dim("unloaded").incremental(|s: &Sum| s.grown("Total appdomains unloaded"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrloading_assemblies_loaded",
        context: "netframework.clrloading_assemblies_loaded",
        family: "loading",
        title: "Loaded assemblies",
        units: "assemblies/s",
        priority: 21053,
        dims: &[dim("loaded").incremental(|s: &Sum| s.grown("Total Assemblies"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrloading_classes_loaded",
        context: "netframework.clrloading_classes_loaded",
        family: "loading",
        title: "Loaded classes in all assemblies",
        units: "classes/s",
        priority: 21054,
        dims: &[dim("loaded").incremental(|s: &Sum| s.grown("Total Classes Loaded"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrloading_class_load_failure",
        context: "netframework.clrloading_class_load_failures",
        family: "loading",
        title: "Class load failures",
        units: "failures",
        priority: 21055,
        dims: &[dim("class_load").absolute(|s: &Sum| s.sum("Total # of Load Failures"))],
        ..CHART
    },
];

static MEMORY_CHARTS: [ChartDef<Sum>; 12] = [
    ChartDef {
        id: "{}_clrmemory_allocated_bytes",
        context: "netframework.clrmemory_allocated_bytes",
        family: "memory",
        title: "Allocated bytes on the GC heap",
        units: "bytes/s",
        priority: 21056,
        dims: &[dim("allocated").incremental(|s: &Sum| s.grown("Allocated Bytes/sec"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrmemory_finalization_survivors",
        context: "netframework.clrmemory_finalization_survivors",
        family: "memory",
        title: "Finalization survivors",
        units: "objects",
        priority: 21057,
        dims: &[dim("survivors").absolute(|s: &Sum| s.sum("Finalization Survivors"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrmemory_heap_size",
        context: "netframework.clrmemory_heap_size",
        family: "memory",
        title: "Heap sizes by generation and Gen 0 allocation budget",
        units: "bytes",
        priority: 21058,
        dims: &[
            dim("gen0")
                .named("gen0_budget")
                .absolute(|s: &Sum| s.sum("Gen 0 heap size")),
            dim("gen1").absolute(|s: &Sum| s.sum("Gen 1 heap size")),
            dim("gen2").absolute(|s: &Sum| s.sum("Gen 2 heap size")),
            dim("loh").absolute(|s: &Sum| s.sum("Large Object Heap size")),
        ],
        ..CHART
    },
    ChartDef {
        id: "{}_clrmemory_promoted_bytes",
        context: "netframework.clrmemory_promoted_bytes",
        family: "memory",
        title: "Promoted bytes by generation",
        units: "bytes/s",
        priority: 21059,
        dims: &[
            dim("gen0").incremental(|s: &Sum| s.grown("Gen 0 Promoted Bytes/Sec")),
            dim("gen1").incremental(|s: &Sum| s.grown("Gen 1 Promoted Bytes/Sec")),
        ],
        ..CHART
    },
    ChartDef {
        id: "{}_clrmemory_gc_handles",
        context: "netframework.clrmemory_gc_handles",
        family: "memory",
        title: "GC handles in use",
        units: "handles",
        priority: 21060,
        dims: &[dim("handles").absolute(|s: &Sum| s.sum("# GC Handles"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrmemory_collections",
        context: "netframework.clrmemory_collections",
        family: "memory",
        title: "Garbage collections by generation",
        units: "collections/s",
        priority: 21061,
        dims: &[
            dim("gen0").incremental(|s: &Sum| s.grown("# Gen 0 Collections")),
            dim("gen1").incremental(|s: &Sum| s.grown("# Gen 1 Collections")),
            dim("gen2").incremental(|s: &Sum| s.grown("# Gen 2 Collections")),
        ],
        ..CHART
    },
    ChartDef {
        id: "{}_clrmemory_induced_gc",
        context: "netframework.clrmemory_induced_gc",
        family: "memory",
        title: "Induced garbage collections",
        units: "collections/s",
        priority: 21062,
        dims: &[dim("induced").incremental(|s: &Sum| s.grown("# Induced GC"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrmemory_pinned_objects",
        context: "netframework.clrmemory_pinned_objects",
        family: "memory",
        title: "Pinned objects",
        units: "objects",
        priority: 21063,
        dims: &[dim("pinned").absolute(|s: &Sum| s.sum("# of Pinned Objects"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrmemory_sink_blocks_in_use",
        context: "netframework.clrmemory_sink_blocks_in_use",
        family: "memory",
        title: "Sink blocks in use",
        units: "blocks",
        priority: 21064,
        dims: &[dim("in_use").absolute(|s: &Sum| s.sum("# of Sink Blocks in use"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrmemory_committed_bytes",
        context: "netframework.clrmemory_committed_bytes",
        family: "memory",
        title: "Committed GC virtual memory",
        units: "bytes",
        priority: 21065,
        dims: &[dim("committed").absolute(|s: &Sum| s.sum("# Total committed Bytes"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrmemory_reserved_bytes",
        context: "netframework.clrmemory_reserved_bytes",
        family: "memory",
        title: "Reserved GC virtual memory",
        units: "bytes",
        priority: 21066,
        dims: &[dim("reserved").absolute(|s: &Sum| s.sum("# Total reserved Bytes"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrmemory_gc_time",
        context: "netframework.clrmemory_gc_time",
        family: "memory",
        title: "Time spent in garbage collection",
        units: "percentage",
        priority: 21067,
        dims: &[dim("time")
            .scale(1, 10_000)
            .absolute(|s: &Sum| s.fraction("% Time in GC", 10_000.0))],
        ..CHART
    },
];

static REMOTING: [ChartDef<Sum>; 6] = [
    ChartDef {
        id: "{}_clrremoting_channels",
        context: "netframework.clrremoting_channels",
        family: "remoting",
        title: "Registered channels",
        units: "channels/s",
        priority: 21068,
        dims: &[dim("registered").incremental(|s: &Sum| s.grown("Channels"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrremoting_context_bound_classes_loaded",
        context: "netframework.clrremoting_context_bound_classes_loaded",
        family: "remoting",
        title: "Loaded context-bound classes",
        units: "classes",
        priority: 21069,
        dims: &[dim("loaded").absolute(|s: &Sum| s.sum("Context-Bound Classes Loaded"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrremoting_context_bound_objects",
        context: "netframework.clrremoting_context_bound_objects",
        family: "remoting",
        title: "Allocated context-bound objects",
        units: "objects/s",
        priority: 21070,
        dims: &[
            dim("allocated").incremental(|s: &Sum| s.grown("Context-Bound Objects Alloc / sec"))
        ],
        ..CHART
    },
    ChartDef {
        id: "{}_clrremoting_context_proxies",
        context: "netframework.clrremoting_context_proxies",
        family: "remoting",
        title: "Remoting proxy objects",
        units: "objects/s",
        priority: 21071,
        dims: &[dim("objects").incremental(|s: &Sum| s.grown("Context Proxies"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrremoting_contexts",
        context: "netframework.clrremoting_contexts",
        family: "remoting",
        title: "Total of remoting contexts",
        units: "contexts",
        priority: 21072,
        dims: &[dim("contexts").absolute(|s: &Sum| s.sum("Contexts"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrremoting_calls",
        context: "netframework.clrremoting_remote_calls",
        family: "remoting",
        title: "Remote Procedure Calls (RPC) invoked",
        units: "calls/s",
        priority: 21073,
        dims: &[dim("calls").incremental(|s: &Sum| s.grown("Total Remote Calls"))],
        ..CHART
    },
];

static SECURITY: [ChartDef<Sum>; 4] = [
    ChartDef {
        id: "{}_clrsecurity_link_time_checks",
        context: "netframework.clrsecurity_link_time_checks",
        family: "security",
        title: "Link-time code access security checks",
        units: "checks/s",
        priority: 21074,
        dims: &[dim("linktime").incremental(|s: &Sum| s.grown("# Link Time Checks"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrsecurity_checks_time",
        context: "netframework.clrsecurity_checks_time",
        family: "security",
        title: "Time spent performing runtime code access security checks.",
        units: "percentage",
        priority: 21075,
        dims: &[dim("time")
            .scale(1, 10_000)
            .absolute(|s: &Sum| s.fraction("% Time in RT checks", 10_000.0))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrsecurity_stack_walk_depth",
        context: "netframework.clrsecurity_stack_walk_depth",
        family: "security",
        title: "Depth of the stack",
        units: "depth",
        priority: 21076,
        dims: &[dim("stack").absolute(|s: &Sum| s.largest("Stack Walk Depth"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrsecurity_runtime_checks",
        context: "netframework.clrsecurity_runtime_checks",
        family: "security",
        title: "Runtime code access security checks performed",
        units: "checks/s",
        priority: 21077,
        dims: &[dim("runtime").incremental(|s: &Sum| s.grown("Total Runtime Checks"))],
        ..CHART
    },
];

static LOCKS_AND_THREADS: [ChartDef<Sum>; 7] = [
    ChartDef {
        id: "{}_clrlocksandthreads_current_queue_length",
        context: "netframework.clrlocksandthreads_current_queue_length",
        family: "locks threads",
        title: "Current managed lock waiters",
        units: "threads",
        priority: 21078,
        dims: &[dim("threads").absolute(|s: &Sum| s.sum("Current Queue Length"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrlocksandthreads_queue_length",
        context: "netframework.clrlocksandthreads_queue_length",
        family: "locks threads",
        title: "Threads waited to acquire a managed lock",
        units: "threads/s",
        priority: 21079,
        dims: &[dim("threads").incremental(|s: &Sum| s.grown("Queue Length / sec"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrlocksandthreads_current_logical_threads",
        context: "netframework.clrlocksandthreads_current_logical_threads",
        family: "locks threads",
        title: "Logical threads",
        units: "threads",
        priority: 21080,
        dims: &[dim("logical").absolute(|s: &Sum| s.sum("# of current logical Threads"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrlocksandthreads_current_physical_threads",
        context: "netframework.clrlocksandthreads_current_physical_threads",
        family: "locks threads",
        title: "Physical threads",
        units: "threads",
        priority: 21081,
        dims: &[dim("physical").absolute(|s: &Sum| s.sum("# of current physical Threads"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrlocksandthreads_current_recognized_threads",
        context: "netframework.clrlocksandthreads_current_recognized_threads",
        family: "locks threads",
        title: "Current recognized threads",
        units: "threads",
        priority: 21082,
        dims: &[dim("threads").absolute(|s: &Sum| s.sum("# of current recognized threads"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrlocksandthreads_recognized_threads",
        context: "netframework.clrlocksandthreads_recognized_threads",
        family: "locks threads",
        title: "Threads recognized by the runtime",
        units: "threads/s",
        priority: 21083,
        dims: &[dim("threads").incremental(|s: &Sum| s.grown("# of total recognized threads"))],
        ..CHART
    },
    ChartDef {
        id: "{}_clrlocksandthreads_contentions",
        context: "netframework.clrlocksandthreads_contentions",
        family: "locks threads",
        title: "Fails to acquire a managed lock",
        units: "contentions/s",
        priority: 21084,
        dims: &[dim("contentions").incremental(|s: &Sum| s.grown("Total # of Contentions"))],
        ..CHART
    },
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
        let mut is_replaced = false;
        if let Some(mut ids) = ids.filter(|ids| !ids.is_empty()) {
            ids.sort_unstable();
            is_replaced = !self.pids.is_empty() && self.pids != ids;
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
            let hold = changed || is_replaced;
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
