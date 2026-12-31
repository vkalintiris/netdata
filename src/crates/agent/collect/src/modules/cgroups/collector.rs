// SPDX-License-Identifier: GPL-3.0-or-later
//! The thread `P[cgroups]`: at each tick it reads the enabled cgroups of the last snapshot and charts them.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
};

use nix::unistd::{SysconfVar, sysconf};

use crate::{Charts, Cx, Env, Instance, ModuleDef, Separators, Table, number, read_once, sys};

use super::{
    MODULE,
    charts::{self, Sample},
    function::Row,
    read::{Files, IO, Limits, Reader, SOME},
    record::{Cgroup, Snapshot},
};

/// The charts of services say that another part of the daemon collects them.
const SERVICES_MODULE: ModuleDef = ModuleDef {
    module: "systemd",
    ..MODULE
};

/// More values for each cgroup, with charts of their own, as those that eBPF counts. Each source is given to
/// [`Collector::new`] and keeps its state of a cgroup by its `instance`.
pub(super) trait Source: Send {
    /// Once at each tick, before the cgroups.
    fn tick(&mut self, cx: &Cx<'_>, snapshot: &Snapshot);
    /// An enabled cgroup, after its other charts were updated. [`instance`] makes the instance of its charts.
    fn update(&mut self, cx: &Cx<'_>, snapshot: &Snapshot, cgroup: &Cgroup);
    /// It is gone: end the charts of it.
    fn remove(&mut self, instance: u64);
}

/// What the charts of a cgroup have in common. `{}` in a context stands for its prefix.
pub(super) fn instance(cgroup: &Cgroup) -> Instance {
    let cpu = match cgroup.context_prefix() {
        "" => "1 core",
        _ => "1000 mCPU",
    };
    Instance::new(cgroup.chart_type())
        .context(cgroup.context_prefix())
        .title(cpu)
        .labels(cgroup.labels.clone())
}

struct Tables {
    container: Table<Sample>,
    cpu_limit: Table<Sample>,
    memory_limit: Table<Sample>,
    service: Table<Sample>,
    service_stall: Table<Sample>,
}

/// What of the host all cgroups are compared with.
#[derive(Clone, Copy)]
struct Host {
    hz: i32,
    page_size: i32,
    cpus: u64,
    /// Bytes; zero when it is not known, and then there are no charts of limits of memory.
    ram: u64,
}

/// One enabled cgroup.
struct Monitored {
    cgroup: Arc<Cgroup>,
    files: Files,
    limits: Limits,
    sample: Sample,
    /// Of a container or of a service.
    charts: Charts<Sample>,
    cpu_limit: Charts<Sample>,
    memory_limit: Charts<Sample>,
    stall: Charts<Sample>,
    /// The CPU time at the last sample of the chart of the limit, in percent of a tick. None without the chart.
    used_before: Option<f64>,
    /// The total of the pressure of a service at its last sample.
    stall_before: Option<u64>,
    /// The part of the row of the Function that is not in a chart.
    throttled: Arc<AtomicU64>,
    /// The generation of the charts that the published row reads.
    row_of: Option<u32>,
}

impl Monitored {
    fn new(cgroup: &Arc<Cgroup>, snapshot: &Snapshot, tables: &Tables, host: Host) -> Self {
        let instance = instance(cgroup);
        let charts = if cgroup.service {
            &tables.service
        } else {
            &tables.container
        };
        Self {
            files: Files::find(&snapshot.hierarchy, cgroup, snapshot.in_kubernetes),
            limits: Limits::default(),
            sample: Sample {
                unified: snapshot.hierarchy.is_unified(),
                hz: host.hz,
                page_size: host.page_size,
                ..Sample::default()
            },
            charts: charts.charts(instance.clone()),
            cpu_limit: tables.cpu_limit.charts(instance.clone()),
            memory_limit: tables.memory_limit.charts(instance.clone()),
            stall: tables.service_stall.charts(instance),
            used_before: None,
            stall_before: None,
            throttled: Arc::default(),
            row_of: None,
            cgroup: cgroup.clone(),
        }
    }

    fn collect(&mut self, cx: &Cx<'_>, reader: &mut Reader, host: Host) {
        let service = self.cgroup.service;
        let unified = self.sample.unified;
        self.sample
            .values
            .read(&self.files, reader, unified, service);

        let cpu_limit = self.cpu_limit(cx, reader, host);
        let memory_limit = self.memory_limit(reader, host);
        self.charts.update(cx, &self.sample);
        match cpu_limit {
            Some(true) => self.cpu_limit.update(cx, &self.sample),
            Some(false) => {
                self.cpu_limit.obsolete();
                self.used_before = None;
            }
            None => {}
        }
        match memory_limit {
            // a limit of zero makes no charts
            Some(true) if self.sample.ram_limit > 0 => self.memory_limit.update(cx, &self.sample),
            Some(false) => self.memory_limit.obsolete(),
            _ => {}
        }
        if service && unified {
            self.update_stall(cx);
        }
        let percent = self.sample.values.throttling.percent;
        self.throttled.store(percent, Relaxed);
    }

    /// Compares the use of CPU with what is allowed. None when this sample does not tell, false when there is nothing
    /// to compare with.
    fn cpu_limit(&mut self, cx: &Cx<'_>, reader: &mut Reader, host: Host) -> Option<bool> {
        if self.cgroup.service || !self.sample.values.cpu.updated || !self.files.has_cpu_limit() {
            return None;
        }
        let unified = self.sample.unified;
        let percent = self.limits.cpu(&mut self.files, reader, unified, host.cpus);
        // the variable of the alerts is there one sample before the chart
        if self.sample.cpu_limit.is_none() {
            self.sample.cpu_limit = Some(f64::NAN);
            return None;
        }
        if percent <= 0.0 {
            self.sample.cpu_limit = Some(f64::NAN);
            return Some(false);
        }
        let cpu = &self.sample.values.cpu;
        let used = cpu.user.wrapping_add(cpu.system) as f64 * 100.0;
        let before = self.used_before.replace(used).unwrap_or(used);
        let of_limit = 100.0 * (used - before) / (percent * f64::from(cx.tick.update_every));
        // a counter that went back is no use
        self.sample.used_of_limit = of_limit.max(0.0) as i64;
        self.sample.cpu_limit = Some(percent);
        Some(true)
    }

    /// As [`Self::cpu_limit`], for memory.
    fn memory_limit(&mut self, reader: &mut Reader, host: Host) -> Option<bool> {
        if self.cgroup.service || self.sample.values.usage.is_none() || host.ram == 0 {
            return None;
        }
        if !self.limits.memory(&mut self.files, reader) {
            // the variable of the alerts is there even when the limit never was
            self.sample.memory_limit.get_or_insert(f64::NAN);
            return Some(false);
        }
        self.sample.memory_limit = Some(self.limits.memory as f64 / (1024.0 * 1024.0));
        self.sample.ram_limit = self.limits.memory.min(host.ram);
        Some(true)
    }

    /// The counter of pressure of a service can be a new one under the same path, and then it gives no rate.
    fn update_stall(&mut self, cx: &Cx<'_>) {
        let values = &self.sample.values;
        let stall = values.pressure.get(IO).and_then(|io| io.side(SOME));
        let Some(total) = stall.map(|stall| stall.total) else {
            self.stall.restart_rates();
            return;
        };
        let replaced = values.service_io.replaced;
        if self
            .stall_before
            .replace(total)
            .is_none_or(|before| replaced || total < before)
        {
            self.stall.restart_rates();
        }
        self.stall.update(cx, &self.sample);
    }

    /// Publishes the row of the Function, again when its charts changed.
    fn publish(&mut self, env: &Env) {
        let generation = self.charts.generation();
        if self.row_of != Some(generation) {
            self.row_of = Some(generation);
            let row = Row::new(&self.cgroup, &self.charts, self.throttled.clone());
            let rows = &env.setup.shared.cgroup_rows;
            rows.put(&self.cgroup.instance.to_string(), row);
        }
    }

    fn end(mut self) {
        self.charts.obsolete();
        self.cpu_limit.obsolete();
        self.memory_limit.obsolete();
        self.stall.obsolete();
    }
}

pub(super) struct Collector {
    env: Env,
    tables: Tables,
    host: Host,
    reader: Reader,
    monitored: HashMap<u64, Monitored>,
    sources: Vec<Box<dyn Source>>,
    /// The snapshot whose cgroups are known.
    known: Option<Arc<Snapshot>>,
    /// A file could not be read in the last update.
    is_missing: bool,
}

/// The CPUs of the host, as the kernel counts them.
fn cpus() -> u64 {
    let count = |name| {
        sysconf(name)
            .ok()
            .flatten()
            .and_then(|n| u64::try_from(n).ok())
    };
    let more_than_one = |name| count(name).filter(|n| *n > 1);
    more_than_one(SysconfVar::_NPROCESSORS_ONLN)
        .or_else(|| more_than_one(SysconfVar::_NPROCESSORS_CONF))
        .unwrap_or(1)
}

fn host_ram(env: &Env) -> u64 {
    let path = env.host_path("/proc/meminfo");
    let total = read_once(&path).ok().and_then(|text| {
        let [name, value] = Separators::new(":").first(text.lines().next()?)?;
        name.starts_with("MemTotal")
            .then(|| number(value).saturating_mul(1024))
    });
    total.unwrap_or_else(|| {
        tracing::error!(
            "cannot read '{}': no charts of limits of memory",
            path.display()
        );
        0
    })
}

impl Collector {
    pub fn new(env: &Env, sources: Vec<Box<dyn Source>>) -> Self {
        let services = env.setup.env(&SERVICES_MODULE);
        let clock_ticks = sysconf(SysconfVar::CLK_TCK).ok().flatten();
        Self {
            env: env.clone(),
            tables: Tables {
                container: env.table(&charts::CONTAINER),
                cpu_limit: env.table(&charts::CPU_LIMIT),
                memory_limit: env.table(&charts::MEMORY_LIMIT),
                service: services.table(&charts::SERVICE),
                service_stall: services.table(&charts::SERVICE_STALL),
            },
            host: Host {
                hz: clock_ticks
                    .and_then(|hz| i32::try_from(hz).ok())
                    .unwrap_or(100),
                page_size: i32::try_from(sys::page_size()).unwrap_or(4096),
                cpus: cpus(),
                ram: host_ram(env),
            },
            reader: Reader::default(),
            monitored: HashMap::new(),
            sources,
            known: None,
            is_missing: false,
        }
    }

    /// Ends what is not in the snapshot any more, before what is new takes its chart ids.
    fn forget_gone(&mut self, snapshot: &Arc<Snapshot>) {
        if self
            .known
            .as_ref()
            .is_some_and(|known| Arc::ptr_eq(known, snapshot))
        {
            return;
        }
        self.known = Some(snapshot.clone());
        let enabled = snapshot.cgroups.iter().filter(|c| c.is_enabled());
        let enabled: HashSet<u64> = enabled.map(|c| c.instance).collect();
        let rows = &self.env.setup.shared.cgroup_rows;
        for (instance, gone) in self
            .monitored
            .extract_if(|instance, _| !enabled.contains(instance))
        {
            gone.end();
            rows.remove(&instance.to_string());
            for source in &mut self.sources {
                source.remove(instance);
            }
        }
    }

    pub fn collect(&mut self, cx: &Cx<'_>) {
        let registry = &self.env.setup.shared.cgroups;
        // Not at once: a service that restarts has no cgroup for a moment. A scan in that moment would forget it, and the
        // next one, which finds it again, comes much later.
        if std::mem::take(&mut self.is_missing) {
            registry.read_failed();
        }
        let snapshot = registry.snapshot();
        self.forget_gone(&snapshot);
        for source in &mut self.sources {
            source.tick(cx, &snapshot);
        }
        for cgroup in snapshot.cgroups.iter().filter(|c| c.is_enabled()) {
            let monitored = self
                .monitored
                .entry(cgroup.instance)
                .or_insert_with(|| Monitored::new(cgroup, &snapshot, &self.tables, self.host));
            monitored.collect(cx, &mut self.reader, self.host);
            monitored.publish(&self.env);
            for source in &mut self.sources {
                source.update(cx, &snapshot, cgroup);
            }
        }
        self.is_missing = std::mem::take(&mut self.reader.failed);
    }
}
