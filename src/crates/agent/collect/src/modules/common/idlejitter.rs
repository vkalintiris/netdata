// SPDX-License-Identifier: GPL-3.0-or-later
//! How much longer than asked a thread sleeps: a sign of a CPU that has no time to spare.

use std::time::{Duration, Instant};

use crate::{ChartDef, Env, Failure, Instance, ModuleDef, Start, Stop, Tick, dim};

pub(in crate::modules) const MODULE: ModuleDef = ModuleDef {
    name: "idlejitter",
    job: "measurements",
    plugin: "idlejitter.plugin",
    module: "",
    master_switch: None,
    switch_section: "plugins",
    enabled: true,
    patience: 0,
    own_section: "plugin:idlejitter",
    thread: "P[idlejitter]",
    start: Start::Loop(start),
    on_end: None,
};

const SLEEP_MS: i64 = 20;

/// The oversleep of one interval, in microseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Jitter {
    min: u64,
    max: u64,
    total: u64,
    count: u64,
}

impl Jitter {
    fn add(&mut self, error: u64) {
        self.min = if self.count == 0 {
            error
        } else {
            self.min.min(error)
        };
        self.max = self.max.max(error);
        self.total += error;
        self.count += 1;
    }
    fn average(&self) -> Option<u64> {
        self.total.checked_div(self.count)
    }
}

static CHARTS: [ChartDef<Jitter>; 1] = [ChartDef {
    type_id: "system",
    id: "idlejitter",
    family: "idlejitter",
    title: "CPU Idle Jitter",
    units: "microseconds lost/s",
    priority: 800,
    dims: &[
        dim("min").absolute(|j: &Jitter| j.min.into()),
        dim("max").absolute(|j: &Jitter| j.max.into()),
        dim("average").absolute(|j: &Jitter| crate::Value::or_gap(j.average())),
    ],
    ..ChartDef::AREA
}];

/// Sleeps as precisely as it can, and still ends in time when a long sleep is configured.
fn sleep(stop: &Stop, time: Duration) -> bool {
    if time <= Duration::from_secs(1) {
        std::thread::sleep(time);
        !stop.is_set()
    } else {
        stop.sleep(time)
    }
}

fn start(env: &Env) -> Result<crate::Body, Failure> {
    let options = env.options();
    options.moved_from("plugin:idlejitter", "loop time in ms", "loop time");
    let mut given = options.milliseconds("loop time", SLEEP_MS);
    if given <= 0 {
        given = SLEEP_MS;
        options.set_milliseconds("loop time", given);
    }
    let pause = Duration::from_millis(given.unsigned_abs());
    let update_every = env.setup.update_every;
    let table = env.table(&CHARTS);
    Ok(Box::new(move |worker| {
        let interval = Duration::from_secs(update_every.into());
        let mut charts = table.charts(Instance::default());
        while !worker.stop.is_set() {
            let mut jitter = Jitter::default();
            let mut elapsed = Duration::ZERO;
            while elapsed < interval {
                let before = Instant::now();
                if !sleep(&worker.stop, pause) {
                    return;
                }
                let slept = before.elapsed();
                elapsed += slept;
                let over = slept.saturating_sub(pause).as_micros();
                jitter.add(u64::try_from(over).unwrap_or(u64::MAX));
            }
            worker.work(Tick::read(update_every), |cx| charts.update(cx, &jitter));
        }
    }))
}
