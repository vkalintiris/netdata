// SPDX-License-Identifier: GPL-3.0-or-later
//! `[plugins] profile`: charts with random values, to measure the daemon under a load of any size.
//!
//! - Needs: `[plugin:profile]`, and the local host for the charts.
//! - Gives: nothing.
//! - Runs: `number of threads` threads. Each first stores the past, as fast as it can, then collects on time.
//! - Start: with the collectors. Stop: [`Step::CollectorsStreaming`].

use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use nd_base::Seconds;
use nd_model::collect::{Now, Timing};
use nd_model::{Chart, ChartSpec, Dimension, DimensionSpec, Host};

use crate::boot::Agent;
use crate::frame::Parts;
use crate::settings::Settings;
use crate::shutdown::Step;

const SECTION: &str = "plugin:profile";
const SECOND: u64 = 1_000_000;

#[derive(Debug, Clone, Copy, PartialEq)]
struct Load {
    update_every: u32,
    threads: usize,
    charts: usize,
    dimensions: usize,
    /// How many seconds of the past are stored first.
    backfill: u64,
}

fn load(settings: &Settings, least: u32) -> Load {
    let config = &settings.config;
    let mut update_every = config.get_duration_seconds(SECTION, "update every", 1);
    if update_every < least.into() {
        update_every = least.into();
        config.set_duration_seconds(SECTION, "update every", update_every);
    }
    let number = |name, default| config.get_number(SECTION, name, default).max(0);
    let count = |name| usize::try_from(number(name, 2)).unwrap_or(0);
    Load {
        update_every: u32::try_from(update_every).unwrap_or(least).max(1),
        threads: count("number of threads"),
        charts: count("number of charts"),
        dimensions: count("number of dimensions per chart"),
        backfill: number("seconds to backfill", 600).unsigned_abs(),
    }
}

/// Values from -16 to 16 that need not be good, only cheap (xorshift).
struct Random(u64);

impl Random {
    fn next(&mut self) -> i64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        i64::try_from(self.0 % 33).unwrap_or(0) - 16
    }
}

type Defined = (Arc<Chart>, Vec<Arc<Dimension>>);

fn define(host: &Arc<Host>, load: Load, first: usize, now: Now) -> Vec<Defined> {
    let seconds = Seconds::try_from(now.wall / SECOND).unwrap_or(Seconds::MAX);
    let mut charts = Vec::new();
    for index in 0..load.charts {
        let number = first + index + 1;
        let spec = ChartSpec {
            type_id: "profile",
            id: &format!("chart_{number}"),
            title: "profile_title",
            units: "profile_units",
            family: "profile_family",
            context: "profile_context",
            plugin: "profile_plugin",
            module: "profile_module",
            priority: i32::try_from(12_345_678 + number).unwrap_or(i32::MAX),
            update_every: load.update_every,
            // one of each thread is enough to look at
            hidden: index > 0,
            ..ChartSpec::default()
        };
        let Ok(chart) = host.define_chart(&spec, seconds) else {
            break;
        };
        let dimensions = (0..load.dimensions).filter_map(|index| {
            let id = &format!("dim_{index}");
            let spec = DimensionSpec {
                id,
                ..DimensionSpec::default()
            };
            chart.define_dimension(&spec, seconds).ok()
        });
        let dimensions = dimensions.collect();
        charts.push((chart, dimensions));
    }
    charts
}

/// `false` when the host takes no samples any more.
fn collect(charts: &[Defined], random: &mut Random, now: Now) -> bool {
    charts.iter().all(|(chart, dimensions)| {
        let Ok(mut update) = chart.begin_update(now) else {
            return false;
        };
        for dimension in dimensions {
            if update.set(dimension, random.next()).is_err() {
                return false;
            }
        }
        update.finish(Timing::Now);
        true
    })
}

fn run(host: &Arc<Host>, load: Load, first: usize, stopped: &mpsc::Receiver<()>) {
    let every = u64::from(load.update_every) * SECOND;
    let start = Now::read();
    let mut random = Random(start.wall | 1);
    let past = start.wall.saturating_sub(load.backfill * SECOND);
    // at a multiple of the interval, as all samples are stored
    let mut wall = past - past % every;
    let charts = define(host, load, first, start);
    loop {
        let now = Now::read();
        // the samples of the past are taken as fast as they are stored
        let pause = Duration::from_micros(wall.saturating_sub(now.wall));
        if stopped.recv_timeout(pause) != Err(RecvTimeoutError::Timeout) {
            return;
        }
        if !collect(&charts, &mut random, Now { wall, ..now }) {
            return;
        }
        wall += every;
    }
}

pub fn start(parts: &mut Parts, agent: &Agent) {
    let (settings, localhost) = (&agent.settings, &agent.localhost);
    if !settings.plugins.profile {
        return;
    }
    let load = load(settings, localhost.info().update_every);
    for thread in 0..load.threads {
        let host = localhost.clone();
        let (stop, stopped) = mpsc::channel::<()>();
        parts.thread(
            Step::CollectorsStreaming,
            "profile plugin",
            &format!("PROFILER[{thread}]"),
            move || drop(stop),
            move || run(&host, load, 100_000_000 + thread * 1_000_000, &stopped),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_values_have_the_range_and_differ() {
        let mut random = Random(1);
        let values: Vec<i64> = (0..1000).map(|_| random.next()).collect();
        assert_eq!(values.iter().min(), Some(&-16));
        assert_eq!(values.iter().max(), Some(&16));
    }
}
