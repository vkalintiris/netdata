// SPDX-License-Identifier: GPL-3.0-or-later
//! The time each core spent in each idle state.

use std::path::PathBuf;

use nd_base::Algorithm;
use nix::{
    sched::{CpuSet, sched_getaffinity, sched_setaffinity},
    unistd::Pid,
};

use crate::{
    Attribute, ChartDef, Cx, DimensionSpec, DynChart, DynDim, DynTable, Env, Instance, KeptFile,
    Separators, Switch, Toggle, Value, number, read_once, signed,
};

/// A `:` separates words as white space does.
const COLON: Separators = Separators::new(":");

static CHART: ChartDef<()> = ChartDef {
    type_id: "cpu",
    id: "{}",
    context: "cpuidle.cpu_cstate_residency_time",
    family: "cpuidle",
    title: "C-state residency time",
    units: "percentage",
    priority: 1005,
    switch: Switch::OnDemand("cpu idle states", Toggle::No),
    ..ChartDef::STACKED
};

struct State {
    id: String,
    name: String,
    time: Attribute,
    value: Option<i64>,
}

struct Core {
    /// The time it ran, in microseconds, now and at the last sample.
    active: u64,
    last_active: u64,
    states: Vec<State>,
    scanned: bool,
    chart: DynChart,
}

pub(super) struct Cpuidle {
    /// None when it is off.
    schedstat: Option<KeptFile>,
    table: DynTable,
    /// With `%zu` for the core and then for the state.
    name_path: PathBuf,
    time_path: PathBuf,
    keep_open: bool,
    /// Some core had states, so the others get a chart too.
    any_states: bool,
    cores: Vec<Core>,
}

fn file_of(template: &std::path::Path, core: usize, state: usize) -> PathBuf {
    let path = template.to_string_lossy();
    let path = path.replacen("%zu", &core.to_string(), 1);
    path.replacen("%zu", &state.to_string(), 1).into()
}

/// The states there are now, in the order of the kernel. None when one cannot be read.
fn scan(
    name_path: &std::path::Path,
    time_path: &std::path::Path,
    core: usize,
    keep_open: bool,
) -> Option<Vec<State>> {
    let mut states = Vec::new();
    loop {
        let path = file_of(name_path, core, states.len());
        if !path.exists() {
            return Some(states);
        }
        let name = read_once(&path).ok()?.trim().to_owned();
        if name.is_empty() {
            return None;
        }
        states.push(State {
            id: name.to_ascii_lowercase(),
            name,
            time: Attribute::new(file_of(time_path, core, states.len())).keep_open(keep_open),
            value: None,
        });
    }
}

/// Runs a thread on a core for a moment, so that the kernel brings its counters up to date.
fn wake(core: usize) {
    let mut cores = CpuSet::new();
    let allowed = sched_getaffinity(Pid::from_raw(0));
    if cores.set(core).is_err() || allowed.is_ok_and(|set| !set.is_set(core).unwrap_or(false)) {
        return;
    }
    let thread = std::thread::spawn(move || sched_setaffinity(Pid::from_raw(0), &cores));
    if let Ok(Err(error)) = thread.join() {
        tracing::debug!("cannot run on core {core}: {error}");
    }
}

impl Cpuidle {
    pub(super) fn new(env: &Env, count: usize) -> Self {
        let keep_open = env
            .options()
            .boolean("keep cpuidle files open", count <= 24);
        let table = env.dynamic(&CHART);
        let schedstat = env.path("schedstat filename to monitor", "/proc/schedstat");
        let name_path = env.path(
            "cpuidle name filename to monitor",
            "/sys/devices/system/cpu/cpu%zu/cpuidle/state%zu/name",
        );
        let time_path = env.path(
            "cpuidle time filename to monitor",
            "/sys/devices/system/cpu/cpu%zu/cpuidle/state%zu/time",
        );
        let schedstat = (table.toggle() != Toggle::No)
            .then(|| KeptFile::open(schedstat).ok())
            .flatten();
        Self {
            schedstat,
            table,
            name_path,
            time_path,
            keep_open,
            any_states: false,
            cores: Vec::new(),
        }
    }

    /// The time each core ran. False when the file cannot be used.
    fn read_active(&mut self) -> bool {
        let Some(Ok(text)) = self.schedstat.as_mut().map(KeptFile::read) else {
            return false;
        };
        let mut found = 0;
        for line in text.lines() {
            let mut words = COLON.words(line);
            let Some(core) = words.next().and_then(|key| key.strip_prefix("cpu")) else {
                continue;
            };
            // the line has ten words; the seventh number is the time it ran, in nanoseconds
            let (Some(active), Some(_)) = (words.nth(6), words.nth(1)) else {
                return false;
            };
            found += 1;
            let core = usize::try_from(number(core)).unwrap_or(usize::MAX);
            if core >= found {
                return false;
            }
            if self.cores.len() < found {
                let id = format!("cpu{core}");
                let instance = Instance::new(format!("{id}_cpuidle"))
                    .priority(i32::try_from(core).unwrap_or(0))
                    .label("cpu", id);
                self.cores.push(Core {
                    active: 0,
                    last_active: 0,
                    states: Vec::new(),
                    scanned: false,
                    chart: self.table.chart(instance),
                });
            }
            if let Some(core) = self.cores.get_mut(core) {
                core.active = number(active) / 1000;
            }
        }
        true
    }

    pub(super) fn collect(&mut self, cx: &Cx<'_>) {
        if !self.read_active() {
            return;
        }
        let mut woken = false;
        for (number, core) in self.cores.iter().enumerate() {
            if core.active == core.last_active {
                wake(number);
                woken = true;
            }
        }
        if woken && !self.read_active() {
            return;
        }
        for (number, core) in self.cores.iter_mut().enumerate() {
            core.last_active = core.active;
            // a state may appear when a driver loads
            let grown =
                core.scanned && file_of(&self.name_path, number, core.states.len()).exists();
            if !core.scanned || grown {
                let found = scan(&self.name_path, &self.time_path, number, self.keep_open);
                core.scanned = found.is_some();
                core.states = found.unwrap_or_default();
                if !core.scanned {
                    continue;
                }
            }
            for state in &mut core.states {
                state.value = state.time.read(cx.tick.uptime, signed);
            }
            if core.states.iter().any(|state| state.value.is_none()) {
                core.scanned = false;
                continue;
            }
            self.any_states |= !core.states.is_empty();
            if !(self.any_states || self.table.toggle() == Toggle::Yes) {
                continue;
            }
            let dimension = |id, name, value| DynDim {
                spec: DimensionSpec {
                    id,
                    name,
                    algorithm: Algorithm::PercentOfIncrementalRow,
                    multiplier: 1,
                    divisor: 1,
                    hidden: false,
                },
                value,
            };
            let active = dimension("active", "C0 (active)", Value::from(core.active));
            let states = core
                .states
                .iter()
                .map(|s| dimension(&s.id, &s.name, Value::or_gap(s.value)));
            core.chart.update(cx, std::iter::once(active).chain(states));
        }
    }
}
