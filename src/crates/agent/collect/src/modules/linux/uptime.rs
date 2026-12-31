// SPDX-License-Identifier: GPL-3.0-or-later
//! `/proc/uptime`.

use nix::time::{ClockId, clock_gettime};

use super::proc_module;
use crate::{
    ChartDef, Charts, Cx, Env, Failure, Instance, KeptFile, Module, ModuleDef, Separators, Start,
    Value, decimal, dim,
};

pub(super) const MODULE: ModuleDef = proc_module("/proc/uptime", "uptime", Start::Module(start));

/// Milliseconds.
type Uptime = i64;

static CHARTS: [ChartDef<Uptime>; 1] = [ChartDef {
    type_id: "system",
    id: "uptime",
    family: "uptime",
    title: "System Uptime",
    units: "seconds",
    priority: 1000,
    dims: &[dim("uptime").scale(1, 1000).absolute(|u| Value::from(*u))],
    ..ChartDef::LINE
}];

struct Collector {
    file: KeptFile,
    /// Decided at the first sample: the clock, when it agrees with the file.
    use_clock: Option<bool>,
    charts: Charts<Uptime>,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let path = env.path("filename to monitor", "/proc/uptime");
    Ok(Box::new(Collector {
        file: KeptFile::open(path)?,
        use_clock: None,
        charts: env.table(&CHARTS).charts(Instance::default()),
    }))
}

/// Since the host booted, including the time it was suspended.
fn boot_clock() -> Option<i64> {
    let time = clock_gettime(ClockId::CLOCK_BOOTTIME).ok()?;
    Some(time.tv_sec() * 1000 + time.tv_nsec() / 1_000_000)
}

fn parse(text: &str) -> Option<i64> {
    let [seconds] = Separators::SPACE.first(text.lines().next()?)?;
    Some((decimal(seconds) * 1000.0) as i64)
}

impl Module for Collector {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let uptime = match self.use_clock {
            Some(true) => boot_clock(),
            Some(false) => parse(self.file.read()?),
            None => {
                let (clock, file) = (boot_clock(), parse(self.file.read()?));
                // a container may say that it is younger than the host
                let agree = matches!((clock, file), (Some(c), Some(f)) if c.abs_diff(f) <= 1000);
                if agree || file.is_some() {
                    self.use_clock = Some(agree);
                }
                if agree { clock } else { file }
            }
        };
        let uptime = uptime.ok_or_else(|| Failure::Skip("the uptime cannot be read".into()))?;
        self.charts.update(cx, &uptime);
        Ok(())
    }
}
