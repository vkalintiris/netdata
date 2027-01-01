// SPDX-License-Identifier: GPL-3.0-or-later
//! The processor of graphics of Apple Silicon: how busy it is, in which states, at which clock, its power and temperature.
//!
//! IOReport counts the time in each state and the energy, and the registry has the clocks of the states. The temperature is
//! that of the sensors which IOHID names after it, as on an M1, or else of the keys of the SMC.

use std::{
    io,
    sync::atomic::{AtomicBool, Ordering::Relaxed},
    time::Duration,
};

use nd_sys::macos::ioreport::{Channel, Data};

use super::{
    macos_module,
    sensors::{Misses, at_intervals, thousandths},
};
use crate::{
    ChartDef, Charts, Cx, DynChart, Env, Every, Failure, Instance, Module, ModuleDef, Start, Tick,
    dim, dyn_dim,
};

mod system;

pub(super) const MODULE: ModuleDef = ModuleDef {
    // the interfaces without documentation can hang
    thread: "P[macos gpu]",
    on_end: Some(|shared| shared.graphics.leave_all()),
    ..macos_module("gpu", "gpu", "gpu", Start::Module(system::start))
};

/// Two samples that are further from each other have a sleep of the Mac between them.
const STALE_AFTER: Duration = Duration::from_secs(30);

/// Which sensors of the graphics the module of the sensors shows: those that this one does not have.
#[derive(Default)]
pub(crate) struct Graphics {
    leaves_temperature: AtomicBool,
    leaves_power: AtomicBool,
}

impl Graphics {
    pub fn leave_all(&self) {
        self.leaves_temperature.store(true, Relaxed);
        self.leaves_power.store(true, Relaxed);
    }
    /// True until it is known.
    pub fn has_temperature(&self) -> bool {
        !self.leaves_temperature.load(Relaxed)
    }
    pub fn has_power(&self) -> bool {
        !self.leaves_power.load(Relaxed)
    }
}

/// What the states say about some time.
#[derive(Debug, PartialEq)]
struct Usage {
    /// In percent of the time.
    utilization: f64,
    megahertz: f64,
    /// Of each clock, in percent of the time that it was busy.
    shares: Vec<f64>,
}

const USAGE: ChartDef<Usage> = ChartDef {
    type_id: "macos",
    family: "gpu",
    ..ChartDef::LINE
};
static USAGE_CHARTS: [ChartDef<Usage>; 2] = [
    ChartDef {
        id: "gpu_utilization",
        title: "GPU Utilization",
        units: "percentage",
        priority: 69980,
        dims: &[dim("utilization")
            .scale(1, 1000)
            .absolute(|u| thousandths(u.utilization))],
        ..USAGE
    },
    ChartDef {
        id: "gpu_clock_freq",
        title: "GPU Clock Frequency",
        units: "MHz",
        priority: 69981,
        dims: &[dim("frequency")
            .scale(1, 1000)
            .absolute(|u| thousandths(u.megahertz))],
        ..USAGE
    },
];

static STATES_CHART: ChartDef<()> = ChartDef {
    type_id: "macos",
    id: "gpu_performance_state_residency",
    family: "gpu",
    title: "GPU Performance State Residency",
    units: "percentage",
    priority: 69983,
    ..ChartDef::STACKED
};

static POWER_CHART: [ChartDef<f64>; 1] = [ChartDef {
    type_id: "macos",
    id: "gpu_power_draw",
    family: "gpu",
    title: "GPU Power Draw",
    units: "W",
    priority: 69982,
    dims: &[dim("power_draw")
        .scale(1, 1000)
        .absolute(|watts| thousandths(*watts))],
    ..ChartDef::LINE
}];

static TEMPERATURE_CHART: [ChartDef<f64>; 1] = [ChartDef {
    type_id: "macos",
    id: "gpu_temperature",
    family: "gpu",
    title: "GPU Temperature",
    units: "degrees Celsius",
    priority: 69984,
    dims: &[dim("temperature")
        .scale(1, 1000)
        .absolute(|celsius| thousandths(*celsius))],
    ..ChartDef::LINE
}];

/// The channels of IOReport. The energy has two: on macOS 27 the second one stands still most of the time.
const STATES: &str = "GPUPH";
const ENERGY: [&str; 2] = ["GPU Energy", "GPU"];

/// The clocks in megahertz from the table of the power manager: pairs of hertz and millivolts, the first of which is off.
fn clocks(table: &[u8]) -> Vec<f64> {
    let (pairs, rest) = table.as_chunks::<8>();
    if !rest.is_empty() {
        return Vec::new();
    }
    let hertz = |pair: &[u8; 8]| pair.first_chunk().map(|hertz| u32::from_le_bytes(*hertz));
    let clocks = pairs.iter().skip(1).filter_map(hertz);
    clocks.map(|hertz| f64::from(hertz) / 1e6).collect()
}

fn is_idle(state: &str) -> bool {
    state
        .split(|letter: char| !letter.is_ascii_alphanumeric())
        .any(|word| {
            ["idle", "down", "off", "sleep"]
                .iter()
                .any(|idle| word.eq_ignore_ascii_case(idle))
        })
}

/// `None` when the states are not those of the clocks: the first that is not idle has the lowest clock.
fn usage(states: &[(String, i64)], clocks: &[f64]) -> Option<Usage> {
    let times: Vec<f64> = states
        .iter()
        .map(|(_, time)| (*time).max(0) as f64)
        .collect();
    let first = states.iter().position(|(name, _)| !is_idle(name))?;
    let busy = times
        .get(first..)
        .filter(|busy| busy.len() >= clocks.len())?;
    let (all, active): (f64, f64) = (times.iter().sum(), busy.iter().sum());
    if all <= 0.0 {
        return None;
    }
    let share = |time: &f64| if active > 0.0 { time / active } else { 0.0 };
    let shares: Vec<f64> = busy.iter().take(clocks.len()).map(share).collect();
    let megahertz = shares
        .iter()
        .zip(clocks)
        .map(|(share, clock)| share * clock);
    Some(Usage {
        utilization: active / all * 100.0,
        megahertz: megahertz.sum(),
        shares: shares.iter().map(|share| share * 100.0).collect(),
    })
}

fn usage_of(channels: &[Channel], clocks: &[f64]) -> Option<Usage> {
    channels.iter().find_map(|channel| match &channel.data {
        Data::States(states) if channel.name == STATES => usage(states, clocks),
        _ => None,
    })
}

fn joules(channel: &Channel) -> Option<f64> {
    let Data::Number(energy @ 0..) = channel.data else {
        return None;
    };
    let per_joule = match &*channel.unit {
        "mJ" => 1e3,
        "uJ" => 1e6,
        "nJ" => 1e9,
        _ => return None,
    };
    Some(energy as f64 / per_joule)
}

/// In watts, from the first channel that has it.
fn power_of(channels: &[Channel], time: Duration) -> Option<f64> {
    let energy = ENERGY.iter().find_map(|name| {
        let same = channels.iter().filter(|channel| channel.name == *name);
        let energies: Vec<f64> = same.filter_map(joules).collect();
        (!energies.is_empty()).then(|| energies.iter().sum::<f64>())
    })?;
    (!time.is_zero()).then(|| energy / time.as_secs_f64())
}

fn average(values: &[f64]) -> Option<f64> {
    (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
}

/// What the module asks. The temperatures are only those that make sense.
trait Source {
    /// What the channels counted since the last time, and how long that is. `None` the first time.
    fn counted(&mut self, tick: &Tick) -> io::Result<Option<(Duration, Vec<Channel>)>>;
    fn named_temperatures(&mut self, tick: &Tick) -> Vec<f64>;
    /// `None` when the SMC has none, and nothing in it while the graphics have no power.
    fn smc_temperatures(&mut self, tick: &Tick) -> Option<Vec<f64>>;
}

/// Where the temperature comes from, as the label of its chart says it.
const IOHID: &str = "iohid";
const SMC: &str = "smc";

fn from(source: &str) -> Instance {
    Instance::default().label("source", source)
}

struct Gpu<S> {
    env: Env,
    source: S,
    /// Empty: only the temperature can be told.
    clocks: Vec<f64>,
    /// The ids of the dimensions, one for each clock.
    states: Vec<String>,
    usage_charts: Charts<Usage>,
    states_chart: DynChart,
    power_chart: Charts<f64>,
    temperature_chart: Charts<f64>,
    /// The one that answers.
    temperature_source: Option<&'static str>,
    smc_every: u32,
    smc: Every,
    usage_misses: Misses,
    power_misses: Misses,
    temperature_misses: Misses,
}

impl<S: Source> Gpu<S> {
    fn new(env: &Env, source: S, clocks: Vec<f64>, smc_every: u32) -> Self {
        let state = |(at, clock): (usize, &f64)| match clock.round() {
            0.0 => format!("pstate_{at}"),
            clock => format!("pstate_{at}_{clock}mhz"),
        };
        if clocks.is_empty() {
            env.shared().graphics.leaves_power.store(true, Relaxed);
        }
        Self {
            env: env.clone(),
            source,
            states: clocks.iter().enumerate().map(state).collect(),
            clocks,
            usage_charts: env.table(&USAGE_CHARTS).charts(from("ioreport")),
            states_chart: env.dynamic(&STATES_CHART).chart(from("ioreport")),
            power_chart: env.table(&POWER_CHART).charts(from("ioreport")),
            temperature_chart: env.table(&TEMPERATURE_CHART).charts(from(IOHID)),
            temperature_source: None,
            smc_every,
            smc: Every::new(smc_every),
            usage_misses: Misses::default(),
            power_misses: Misses::default(),
            temperature_misses: Misses::default(),
        }
    }

    fn counters(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let (usage, power, result) = match self.source.counted(&cx.tick) {
            Err(error) => (None, None, Err(error.into())),
            Ok(Some((time, channels))) if time <= STALE_AFTER => {
                let usage = usage_of(&channels, &self.clocks);
                let strange = "IOReport does not tell the states of the graphics as expected";
                let result = usage.as_ref().map(|_| ());
                let result = result.ok_or_else(|| Failure::Skip(strange.into()));
                (usage, power_of(&channels, time), result)
            }
            Ok(_) => return Ok(()),
        };
        if let Some(usage) = usage {
            self.usage_misses = Misses::default();
            self.usage_charts.update(cx, &usage);
            let states = self.states.iter().zip(&usage.shares);
            let dims =
                states.map(|(id, share)| dyn_dim(id).scale(1, 1000).absolute(thousandths(*share)));
            self.states_chart.update(cx, dims);
        } else if self.usage_misses.are_too_many() {
            self.usage_charts.obsolete();
            self.states_chart.obsolete();
        }
        let leaves_power = &self.env.shared().graphics.leaves_power;
        if let Some(power) = power {
            self.power_misses = Misses::default();
            self.power_chart.update(cx, &power);
            leaves_power.store(false, Relaxed);
        } else if self.power_misses.are_too_many() {
            self.power_chart.obsolete();
            leaves_power.store(true, Relaxed);
        }
        result
    }

    fn temperature(&mut self, cx: &Cx<'_>) {
        let named = average(&self.source.named_temperatures(&cx.tick));
        let (source, celsius) = if named.is_some() {
            (IOHID, named)
        } else if self.temperature_source == Some(IOHID) {
            (IOHID, None)
        } else if self.smc.due(&cx.tick) {
            match self.source.smc_temperatures(&cx.tick) {
                // the chart has a gap, and goes on when the graphics have power again
                Some(none) if none.is_empty() => {
                    self.temperature_misses = Misses::default();
                    return;
                }
                values => (SMC, values.as_deref().and_then(average)),
            }
        } else {
            return;
        };
        let leaves_temperature = &self.env.shared().graphics.leaves_temperature;
        let Some(celsius) = celsius else {
            if self.temperature_misses.are_too_many() {
                self.temperature_chart.obsolete();
                self.temperature_source = None;
                leaves_temperature.store(true, Relaxed);
            }
            return;
        };
        self.temperature_misses = Misses::default();
        leaves_temperature.store(false, Relaxed);
        if self.temperature_source.replace(source) != Some(source) {
            // the two have different intervals
            self.temperature_chart.obsolete();
            self.temperature_chart.set_instance(from(source));
        }
        let every = if source == SMC { self.smc_every } else { 0 };
        self.temperature_chart
            .update(&at_intervals(cx, every), &celsius);
    }
}

impl<S: Source> Module for Gpu<S> {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        self.temperature(cx);
        if self.clocks.is_empty() {
            return Ok(());
        }
        self.counters(cx)
    }
}

#[cfg(test)]
mod tests;
