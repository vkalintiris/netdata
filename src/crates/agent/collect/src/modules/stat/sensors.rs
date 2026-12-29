// SPDX-License-Identifier: GPL-3.0-or-later
//! Thermal throttling and frequency of each core, from `/sys`.

use std::path::PathBuf;

use nd_base::Algorithm;

use crate::{
    Attribute, ChartDef, Cx, DimensionSpec, DynChart, DynDim, Env, Instance, KeptFile, Separators,
    Switch, Toggle, Value, number, read_once, signed,
};

static CORE_THROTTLING: ChartDef<()> = ChartDef {
    type_id: "cpu",
    id: "core_throttling",
    family: "throttling",
    title: "Core Thermal Throttling Events",
    units: "events/s",
    priority: 1003,
    switch: Switch::OnDemand("core_throttle_count", Toggle::Auto),
    ..ChartDef::LINE
};

static PACKAGE_THROTTLING: ChartDef<()> = ChartDef {
    type_id: "cpu",
    id: "package_throttling",
    family: "throttling",
    title: "Package Thermal Throttling Events",
    units: "events/s",
    priority: 1004,
    switch: Switch::OnDemand("package_throttle_count", Toggle::No),
    ..ChartDef::LINE
};

static FREQUENCY: ChartDef<()> = ChartDef {
    type_id: "cpu",
    id: "cpufreq",
    context: "cpufreq.cpufreq",
    family: "cpufreq",
    title: "Current CPU Frequency",
    units: "MHz",
    priority: 1002,
    switch: Switch::OnDemand("cpu frequency", Toggle::Yes),
    ..ChartDef::LINE
};

/// One number of one core.
struct Reading {
    file: Option<Attribute>,
    value: Option<i64>,
    /// It was read once, so it is a dimension of the chart.
    known: bool,
}

/// The time each core spent at each frequency.
struct TimeInState {
    path: PathBuf,
    /// None when files are not kept open.
    file: Option<KeptFile>,
    /// The ticks of each line at the last sample.
    last: Vec<u64>,
}

impl TimeInState {
    /// The mean frequency since the last call, weighted by the time at each. None without any line.
    fn read(&mut self, keep: bool) -> Option<u64> {
        let once;
        let text = if keep {
            if self.file.is_none() {
                self.file = KeptFile::open(&self.path).ok();
            }
            self.file.as_mut()?.read().ok()?
        } else {
            once = read_once(&self.path).ok()?;
            &once
        };
        mean_frequency(text, &mut self.last)
    }
}

fn mean_frequency(text: &str, last: &mut Vec<u64>) -> Option<u64> {
    let lines = text.lines().count();
    if lines == 0 {
        return None;
    }
    if last.len() < lines {
        last.clear();
        last.resize(lines, 0);
    }
    let (mut ticks, mut sum) = (0u64, 0u64);
    for (line, last) in text.lines().zip(last) {
        let Some([frequency, total]) = Separators::new(":").first(line) else {
            continue;
        };
        let total = number(total);
        let since = total.wrapping_sub(*last);
        *last = total;
        ticks = ticks.wrapping_add(since);
        sum = sum.wrapping_add(number(frequency).wrapping_mul(since));
    }
    Some(sum.checked_div(ticks).unwrap_or(0))
}

struct Core {
    id: String,
    core_throttle: Reading,
    package_throttle: Reading,
    frequency: Reading,
    time_in_state: Option<TimeInState>,
}

/// A chart with one dimension for each core, and where its numbers are.
struct Metric {
    chart: DynChart,
    /// With `%s` for the name of the core.
    path: PathBuf,
    on: bool,
}

impl Metric {
    fn new(env: &Env, def: &'static ChartDef<()>, option: &str, file: &str) -> Self {
        let table = env.dynamic(def);
        Self {
            on: table.toggle() != Toggle::No,
            chart: table.chart(Instance::default()),
            path: env.path(option, &format!("/sys/devices/system/cpu/%s/{file}")),
        }
    }
}

/// The file of this core, when it is there.
fn file_of(template: &std::path::Path, core: &str) -> Option<PathBuf> {
    let path = PathBuf::from(template.to_string_lossy().replacen("%s", core, 1));
    path.exists().then_some(path)
}

pub(super) struct Sensors {
    keep_open: bool,
    core_throttle: Metric,
    package_throttle: Metric,
    frequency: Metric,
    /// With `%s` for the name of the core.
    time_in_state: PathBuf,
    cores: Vec<Option<Core>>,
}

impl Sensors {
    pub(super) fn new(env: &Env, count: usize) -> Self {
        // too many files to open and read every second
        let many = count > 128;
        let options = env.options();
        let keep_open = options.boolean("keep per core files open", !many);
        // these defaults depend on the host, so they are registered before the tables read them
        let unless_many = |toggle| if many { Toggle::No } else { toggle };
        options.toggle("core_throttle_count", unless_many(Toggle::Auto));
        options.toggle("cpu frequency", unless_many(Toggle::Yes));
        let core_throttle = Metric::new(
            env,
            &CORE_THROTTLING,
            "core_throttle_count filename to monitor",
            "thermal_throttle/core_throttle_count",
        );
        let package_throttle = Metric::new(
            env,
            &PACKAGE_THROTTLING,
            "package_throttle_count filename to monitor",
            "thermal_throttle/package_throttle_count",
        );
        let frequency = Metric::new(
            env,
            &FREQUENCY,
            "scaling_cur_freq filename to monitor",
            "cpufreq/scaling_cur_freq",
        );
        let time_in_state = env.path(
            "time_in_state filename to monitor",
            "/sys/devices/system/cpu/%s/cpufreq/stats/time_in_state",
        );
        Self {
            keep_open,
            core_throttle,
            package_throttle,
            frequency,
            time_in_state,
            cores: Vec::new(),
        }
    }

    /// Looks for the files of a core when it is seen for the first time.
    pub(super) fn see(&mut self, number: usize, id: &str) {
        if !(self.core_throttle.on || self.package_throttle.on || self.frequency.on) {
            return;
        }
        if number >= self.cores.len() {
            self.cores.resize_with(number + 1, || None);
        }
        let Some(slot @ None) = self.cores.get_mut(number) else {
            return;
        };
        let reading = |metric: &Metric| Reading {
            file: metric
                .on
                .then(|| file_of(&metric.path, id))
                .flatten()
                .map(|path| Attribute::new(path).keep_open(self.keep_open)),
            value: None,
            known: false,
        };
        *slot = Some(Core {
            id: id.into(),
            core_throttle: reading(&self.core_throttle),
            package_throttle: reading(&self.package_throttle),
            frequency: reading(&self.frequency),
            time_in_state: self
                .frequency
                .on
                .then(|| file_of(&self.time_in_state, id))
                .flatten()
                .map(|path| TimeInState {
                    path,
                    file: None,
                    last: Vec::new(),
                }),
        });
    }

    pub(super) fn collect(&mut self, cx: &Cx<'_>) {
        let now = cx.tick.uptime;
        let cores = &mut self.cores;
        let read = |reading: &mut Reading| {
            reading.value = reading
                .file
                .as_mut()
                .and_then(|file| file.read(now, signed));
            reading.known |= reading.value.is_some();
        };

        if self.core_throttle.on {
            for core in cores.iter_mut().flatten() {
                read(&mut core.core_throttle);
            }
            update(
                &mut self.core_throttle.chart,
                cx,
                cores,
                |c| &c.core_throttle,
                Algorithm::Incremental,
                1,
            );
        }
        if self.package_throttle.on {
            for core in cores.iter_mut().flatten() {
                read(&mut core.package_throttle);
            }
            update(
                &mut self.package_throttle.chart,
                cx,
                cores,
                |c| &c.package_throttle,
                Algorithm::Incremental,
                1,
            );
        }
        if self.frequency.on {
            // the time at each frequency is exact; the current one is for kernels that do not give it
            let mut accurate = false;
            for core in cores.iter_mut().flatten() {
                let mean = core
                    .time_in_state
                    .as_mut()
                    .and_then(|state| state.read(self.keep_open));
                core.frequency.value = mean.map(u64::cast_signed);
                core.frequency.known |= mean.is_some();
                accurate |= mean.is_some_and(|mean| mean != 0);
            }
            if !accurate {
                for core in cores.iter_mut().flatten() {
                    read(&mut core.frequency);
                }
            }
            update(
                &mut self.frequency.chart,
                cx,
                cores,
                |c| &c.frequency,
                Algorithm::Absolute,
                1000,
            );
        }
    }
}

fn update(
    chart: &mut DynChart,
    cx: &Cx<'_>,
    cores: &[Option<Core>],
    of: fn(&Core) -> &Reading,
    algorithm: Algorithm,
    divisor: i32,
) {
    let dims = cores.iter().flatten().filter_map(|core| {
        let reading = of(core);
        reading.known.then(|| DynDim {
            spec: DimensionSpec {
                id: &core.id,
                name: "",
                algorithm,
                multiplier: 1,
                divisor,
                hidden: false,
            },
            value: Value::or_gap(reading.value),
        })
    });
    chart.update(cx, dims);
}

#[cfg(test)]
mod tests {
    use super::mean_frequency;

    #[test]
    fn the_mean_is_weighted_by_the_time() {
        let mut last = Vec::new();
        assert_eq!(mean_frequency("", &mut last), None);
        assert_eq!(mean_frequency("1000 10\n3000 30\n", &mut last), Some(2500));
        assert_eq!(mean_frequency("1000 40\n3000 30\n", &mut last), Some(1000));
        assert_eq!(mean_frequency("1000 40\n3000 30\n", &mut last), Some(0));
    }
}
