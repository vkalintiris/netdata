// SPDX-License-Identifier: GPL-3.0-or-later
//! The hardware sensors: temperatures, fans, voltages, currents, power, energy, humidity and intrusion switches.
//!
//! [`hwmon`] finds the chips and reads them; [`config`] says where `sensors.conf` may be. For each sensor a [`judge::Judge`]
//! decides what is read and what state it is in, and [`charts`] turns that into its charts. The same readings are published as
//! the rows of the Function [`function`]. A read that hangs stops the passes, so each pass says until when its rows are good.
//!
//! Chips are those that exist at the start; the daemon starts the plugin again every day. One of them that goes and comes back
//! is taken up again.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use hwmon::{Chip, Config, ConfigDirs, Kind};
use nd_plugin::{
    Charts, Cx, Environment, Every, Failure, Instance, Module, ModuleDef, Start,
    function_table::Published,
};
use nd_text::sanitize::fix_chart_name;

mod charts;
mod config;
pub mod function;
mod judge;

use charts::Histogram;
use judge::{Attribute, Judge, Sample};

use crate::Shared;

type Env = nd_plugin::Env<Shared>;

pub const MODULE: ModuleDef<Shared> = ModuleDef {
    module: "sensors",
    thread: "SENSORS",
    // the start reads all sensors several times, and some buses take seconds for each
    patience: 600,
    on_end: Some(|shared| shared.sensors.rows.clear()),
    ..ModuleDef::new("debugfs", "libsensors", Start::Module(start))
};

/// The intervals that sensors may be read at, when they answer too slowly for the one of the host.
const INTERVALS: [u32; 21] = [
    1, 2, 3, 4, 5, 6, 10, 12, 15, 20, 30, 60, 120, 180, 240, 300, 600, 900, 1200, 1800, 3600,
];
/// Passes over all sensors that are timed at the start.
const TRIALS: usize = 5;
/// Seconds between two looks for a chip that went.
const SEARCH_EVERY: u32 = 10;

/// The rows are old when no pass ended for so many intervals, and at least for so long.
const PASSES_MISSED: u32 = 5;
const LEAST_PATIENCE: Duration = Duration::from_secs(10);

/// What the sensors keep for the Function.
#[derive(Default)]
pub struct Store {
    /// `None`: no configuration is read.
    config: Option<ConfigDirs>,
    rows: Published<function::Row>,
    /// Until when the rows are those of the sensors now.
    good_until: Mutex<Option<Instant>>,
}

impl Store {
    pub fn new(environment: &Environment) -> Self {
        Self {
            config: Some(config::dirs(environment)),
            ..Self::default()
        }
    }

    pub fn has_sensors(&self, sysfs: &Path) -> bool {
        hwmon::scan(sysfs, &self.load().0).is_ok_and(|chips| !chips.is_empty())
    }

    fn load(&self) -> (Config, Vec<hwmon::Warning>) {
        self.config
            .as_ref()
            .map_or_else(Default::default, Config::load)
    }

    /// A pass over all sensors ended now.
    fn passed(&self, every: u32) {
        let patience = (Duration::from_secs(every.into()) * PASSES_MISSED).max(LEAST_PATIENCE);
        *self.lock() = Some(Instant::now() + patience);
    }

    fn is_old(&self, now: Instant) -> bool {
        self.lock().is_some_and(|until| now > until)
    }

    fn lock(&self) -> MutexGuard<'_, Option<Instant>> {
        self.good_until
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// One sensor, its texts and its charts.
struct Tracked {
    sensor: hwmon::Sensor,
    judge: Judge,
    /// The part of the chart ids that is its own.
    id: String,
    chip_id: String,
    driver: String,
    device: String,
    subsystem: String,
    path: String,
    device_path: Option<PathBuf>,
    charts: Charts<Sample>,
    /// Some attribute gave a value once, and none does now: the chip may be gone.
    has_answered: bool,
    is_lost: bool,
}

impl Tracked {
    /// Reads the sensor. The flag says whether any attribute gave a value.
    fn read(&mut self) -> (Sample, bool) {
        let mut answered = false;
        let sensor = &self.sensor;
        let sample = self.judge.evaluate(|role| match sensor.read(role) {
            None => Attribute::Absent,
            Some(Err(_)) => Attribute::Unreadable,
            Some(Ok(value)) => {
                answered = true;
                Attribute::Is(value)
            }
        });
        self.is_lost = self.has_answered && !answered;
        self.has_answered |= answered;
        (sample, answered)
    }

    /// Where the chip of this sensor is among those found now. The number of `hwmonN` may be another one, and may have
    /// gone to another chip: the name and the device behind it say which is which.
    fn chip_among(&self, chips: &[Chip], prefix: &Path) -> Option<usize> {
        let same = |chip: &Chip| chip.id == self.chip_id && chip.device_path == self.device_path;
        let at_its_path = |chip: &Chip| same(chip) && path_of(chip, prefix) == self.path;
        chips.iter().position(at_its_path).or_else(|| {
            // without a device only the path tells two chips of one name apart
            self.device_path.as_ref()?;
            let mut found = chips.iter().enumerate().filter(|(_, chip)| same(chip));
            found.next().xor(found.next()).map(|(at, _)| at)
        })
    }

    fn label(&self) -> &str {
        let label = self.sensor.label.as_deref().filter(|l| !l.is_empty());
        label.unwrap_or(&self.sensor.feature)
    }
}

/// `temperature_coretemp-isa-0000_temp1_Package_id_0`.
fn id_of(chip: &Chip, sensor: &hwmon::Sensor) -> String {
    let mut id = format!("{}_{}_{}", sensor.kind.name(), chip.id, sensor.feature);
    if let Some(label) = &sensor.label {
        id.push('_');
        id.push_str(label);
    }
    String::from_utf8_lossy(&fix_chart_name(&id)).into_owned()
}

/// Two chips of one name must not write to one chart.
fn unique(id: String, taken: &mut HashSet<String>) -> String {
    let mut candidate = id.clone();
    let mut number = 1;
    while !taken.insert(candidate.clone()) {
        number += 1;
        candidate = format!("{id}_{number}");
    }
    candidate
}

/// The path as the host knows it.
fn path_of(chip: &Chip, prefix: &Path) -> String {
    let path = match chip.path.strip_prefix(prefix) {
        Ok(rest) if !prefix.as_os_str().is_empty() => Path::new("/").join(rest),
        _ => chip.path.clone(),
    };
    path.to_string_lossy().into_owned()
}

fn track(env: &Env, mut chips: Vec<Chip>) -> Vec<Tracked> {
    // which of two chips of one name gets the suffix must not depend on the `hwmonN` of this boot
    chips.sort_by(|a, b| a.device_path.cmp(&b.device_path));
    let prefix = &env.setup.host_prefix;
    let mut taken = HashSet::new();
    let mut all = Vec::new();
    for chip in chips {
        let path = path_of(&chip, prefix);
        let device = chip.device.clone().unwrap_or_default();
        let subsystem = chip.subsystem.clone().unwrap_or_default();
        let ids: Vec<String> = chip
            .sensors
            .iter()
            .map(|sensor| unique(id_of(&chip, sensor), &mut taken))
            .collect();
        for (sensor, id) in chip.sensors.into_iter().zip(ids) {
            let instance = Instance::new(id.clone())
                .label("feature", sensor.feature.clone())
                .label("label", sensor.label.clone().unwrap_or_default())
                .label("chip_id", chip.id.clone())
                .label("path", path.clone())
                .label("subsystem", subsystem.clone())
                .label("driver", chip.driver.clone());
            all.push(Tracked {
                charts: env.table(charts::of(sensor.kind)).charts(instance),
                judge: Judge::on_trial(),
                id,
                chip_id: chip.id.clone(),
                driver: chip.driver.clone(),
                device: device.clone(),
                subsystem: subsystem.clone(),
                path: path.clone(),
                device_path: chip.device_path.clone(),
                sensor,
                has_answered: false,
                is_lost: false,
            });
        }
    }
    all
}

/// The interval of the host, or the next one in which all sensors are read in a fifth of the time.
fn interval(host: u32, slowest: Duration) -> u32 {
    INTERVALS
        .into_iter()
        .find(|&seconds| seconds >= host && slowest <= Duration::from_secs(seconds.into()) / 5)
        .unwrap_or(host)
}

struct Sensors {
    env: Env,
    all: Vec<Tracked>,
    histogram: Charts<Histogram>,
    every: u32,
    search: Every,
}

impl Sensors {
    /// Takes up the sensors of chips that are there again. They are read through the files that are there now.
    fn find_lost(&mut self) {
        let (config, _) = self.env.shared().sensors.load();
        let Ok(mut chips) = hwmon::scan(&self.env.host_path("/sys"), &config) else {
            return;
        };
        let prefix = &self.env.setup.host_prefix;
        for one in self.all.iter_mut().filter(|one| one.is_lost) {
            let Some(chip) = one
                .chip_among(&chips, prefix)
                .and_then(|at| chips.get_mut(at))
            else {
                continue;
            };
            let is_it = |new: &hwmon::Sensor| {
                new.kind == one.sensor.kind && new.feature == one.sensor.feature
            };
            if let Some(at) = chip.sensors.iter().position(is_it) {
                one.sensor = chip.sensors.remove(at);
                one.judge.ask_again();
            }
        }
    }
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let (config, warnings) = env.shared().sensors.load();
    for warning in warnings {
        tracing::warn!("sensors.conf: {warning}");
    }
    let sysfs = env.host_path("/sys");
    let chips = hwmon::scan(&sysfs, &config).map_err(Failure::disable)?;
    let mut all = track(env, chips);

    let mut answered = false;
    let mut slowest = Duration::ZERO;
    for _ in 0..TRIALS {
        let begin = Instant::now();
        for one in &mut all {
            answered |= one.read().1;
        }
        slowest = slowest.max(begin.elapsed());
    }
    for one in &mut all {
        one.judge.end_trial();
    }
    if !answered {
        return Err(Failure::disable("there is no sensor that can be read"));
    }
    let host = env.setup.update_every;
    let every = interval(host, slowest);
    if every != host {
        tracing::info!(
            priority = "notice",
            "reading the sensors takes up to {slowest:?}: collecting them every {every}s instead of {host}s"
        );
    }

    env.shared().sensors.passed(every);
    Ok(Box::new(Sensors {
        histogram: env.table(&charts::HISTOGRAM).charts(Instance::default()),
        env: env.clone(),
        all,
        every,
        search: Every::new(SEARCH_EVERY),
    }))
}

impl Module for Sensors {
    fn every(&self) -> u32 {
        self.every
    }

    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        if self.all.iter().any(|one| one.is_lost) && self.search.due(&cx.tick) {
            self.find_lost();
        }
        let mut histogram = Histogram::default();
        for one in &mut self.all {
            let (sample, _) = one.read();
            if let Some((from, reason)) = one.judge.transition(&sample) {
                judge::log(one, from, sample.state, &reason);
            }
            one.charts.update(cx, &sample);
            one.judge.shown(&sample);
            if one.sensor.kind == Kind::Temperature
                && let Some(celsius) = sample.input
            {
                histogram.add(celsius);
            }
            let rows = &self.env.shared().sensors.rows;
            rows.put(&one.id, function::Row::new(one, &sample));
        }
        self.histogram.update(cx, &histogram);
        self.env.shared().sensors.passed(self.every);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
