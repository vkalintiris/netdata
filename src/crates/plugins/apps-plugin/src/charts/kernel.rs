// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of what the eBPF plugin counted for applications. They come with its first numbers, and get none while it
//! does not run.

use nd_plugin::{ChartDef, Charts, Cx, Env, Instance, Table, Value, dim};

use super::Sample;

fn page_cache(s: &Sample, value: i64) -> Value {
    if s.kernel.page_cache {
        value.into()
    } else {
        Value::Gap
    }
}

fn directory_cache(s: &Sample, value: u64) -> Value {
    if s.kernel.directory_cache {
        value.into()
    } else {
        Value::Gap
    }
}

fn calls(s: &Sample, value: u64) -> Value {
    if s.kernel.calls {
        value.into()
    } else {
        Value::Gap
    }
}

static KERNEL: [ChartDef<Sample>; 10] = [
    ChartDef {
        type_id: "{}",
        id: "{}_ebpf_cachestat_hit_ratio",
        context: "{}.ebpf_cachestat_hit_ratio",
        family: "page_cache",
        title: "Hit ratio",
        units: "%",
        priority: 20260,
        dims: &[dim("ratio").absolute(|s| page_cache(s, s.usage.ebpf.page_cache.ratio()))],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "{}",
        id: "{}_ebpf_cachestat_dirty_pages",
        context: "{}.ebpf_cachestat_dirty_pages",
        family: "page_cache",
        title: "Number of dirty pages",
        units: "page/s",
        priority: 20261,
        dims: &[dim("pages").incremental(|s| page_cache(s, s.usage.ebpf.page_cache.dirty))],
        ..ChartDef::STACKED
    },
    ChartDef {
        type_id: "{}",
        id: "{}_ebpf_cachestat_access",
        context: "{}.ebpf_cachestat_access",
        family: "page_cache",
        title: "Number of accessed files",
        units: "hits/s",
        priority: 20262,
        dims: &[dim("hits").incremental(|s| page_cache(s, s.usage.ebpf.page_cache.hits))],
        ..ChartDef::STACKED
    },
    ChartDef {
        type_id: "{}",
        id: "{}_ebpf_cachestat_misses",
        context: "{}.ebpf_cachestat_misses",
        family: "page_cache",
        title: "Files out of page cache",
        units: "misses/s",
        priority: 20263,
        dims: &[dim("misses").incremental(|s| page_cache(s, s.usage.ebpf.page_cache.misses))],
        ..ChartDef::STACKED
    },
    ChartDef {
        type_id: "{}",
        id: "{}_ebpf_dc_hit",
        context: "{}.ebpf_dc_hit",
        family: "directory_cache",
        title: "Percentage of directory lookups resolved by the cache.",
        units: "%",
        priority: 20265,
        dims: &[dim("ratio").absolute(|s| directory_cache(s, s.usage.ebpf.directory_cache.ratio()))],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "{}",
        id: "{}_ebpf_dc_reference",
        context: "{}.ebpf_dc_reference",
        family: "directory_cache",
        title: "Count file access.",
        units: "files",
        priority: 20266,
        dims: &[
            dim("files").absolute(|s| directory_cache(s, s.usage.ebpf.directory_cache.references))
        ],
        ..ChartDef::STACKED
    },
    // the ids of the next two never had the name of their context
    ChartDef {
        type_id: "{}",
        id: "{}_ebpf_not_cache",
        context: "{}.ebpf_dc_not_cache",
        family: "directory_cache",
        title: "Files not present inside directory cache.",
        units: "files",
        priority: 20267,
        dims: &[dim("files").absolute(|s| directory_cache(s, s.usage.ebpf.directory_cache.slow))],
        ..ChartDef::STACKED
    },
    ChartDef {
        type_id: "{}",
        id: "{}_ebpf_not_found",
        context: "{}.ebpf_dc_not_found",
        family: "directory_cache",
        title: "Files not found.",
        units: "files",
        priority: 20268,
        dims: &[
            dim("files").absolute(|s| directory_cache(s, s.usage.ebpf.directory_cache.not_found))
        ],
        ..ChartDef::STACKED
    },
    ChartDef {
        type_id: "{}",
        id: "{}_ebpf_file_open",
        context: "{}.ebpf_file_open",
        family: "fds",
        title: "Number of open files",
        units: "calls/s",
        priority: 20220,
        dims: &[dim("calls").incremental(|s| calls(s, s.usage.ebpf.calls.opened))],
        ..ChartDef::STACKED
    },
    ChartDef {
        type_id: "{}",
        id: "{}_ebpf_file_closed",
        context: "{}.ebpf_file_closed",
        family: "fds",
        title: "Files closed.",
        units: "calls/s",
        priority: 20222,
        dims: &[dim("calls").incremental(|s| calls(s, s.usage.ebpf.calls.closed))],
        ..ChartDef::STACKED
    },
];

/// The eBPF plugin has an option for these.
static FAILURES: [ChartDef<Sample>; 2] = [
    ChartDef {
        type_id: "{}",
        id: "{}_ebpf_file_open_error",
        context: "{}.ebpf_file_open_error",
        family: "fds",
        title: "Fails to open files.",
        units: "calls/s",
        priority: 20221,
        dims: &[dim("calls").incremental(|s| s.usage.ebpf.calls.open_failed.into())],
        ..ChartDef::STACKED
    },
    ChartDef {
        type_id: "{}",
        id: "{}_ebpf_file_close_error",
        context: "{}.ebpf_file_close_error",
        family: "fds",
        title: "Fails to close files.",
        units: "calls/s",
        priority: 20223,
        dims: &[dim("calls").incremental(|s| s.usage.ebpf.calls.close_failed.into())],
        ..ChartDef::STACKED
    },
];

pub struct KernelTables {
    all: Table<Sample>,
    failures: Table<Sample>,
}

pub struct KernelCharts {
    all: Charts<Sample>,
    failures: Charts<Sample>,
}

impl KernelTables {
    pub fn new<X>(env: &Env<X>) -> Self {
        Self {
            all: env.table(&KERNEL),
            failures: env.table(&FAILURES),
        }
    }

    pub fn charts(&self, instance: &Instance) -> KernelCharts {
        KernelCharts {
            all: self.all.charts(instance.clone()),
            failures: self.failures.charts(instance.clone()),
        }
    }
}

impl KernelCharts {
    pub(super) fn update(&mut self, cx: &Cx<'_>, sample: &Sample) {
        self.all.update(cx, sample);
        if sample.kernel.failed_calls {
            self.failures.update(cx, sample);
        } else if sample.kernel.calls {
            self.failures.obsolete();
        }
    }

    pub fn obsolete(&mut self) {
        self.all.obsolete();
        self.failures.obsolete();
    }
}
