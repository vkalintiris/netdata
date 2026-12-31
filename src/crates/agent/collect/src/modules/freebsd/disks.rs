// SPDX-License-Identifier: GPL-3.0-or-later
//! Disks, from `kern.devstat`.

use std::collections::HashMap;

use nd_sys::freebsd::disks as devstat;
use nd_sys::freebsd::disks::{FREE, NO_DATA, READ, WRITE};
use nd_text::{PrefixMode, SimplePattern, pattern::Separators};

use super::freebsd_module;
use crate::{
    ChartDef, Charts, Cx, Device, Devices, Env, Failure, Instance, Module, ModuleDef, Start,
    Switch, Table, Toggle, Value, dim,
};

pub(super) const MODULE: ModuleDef = ModuleDef {
    module: "devstat",
    ..freebsd_module("kern.devstat", "kern_devstat", Start::Module(start))
};

/// Bits of `devstat_type_flags`: the kind of a device, and that it passes commands through to another.
const TYPE_MASK: u32 = 0x00f;
const TYPE_DIRECT: u32 = 0x000;
const TYPE_STORAGE_ARRAY: u32 = 0x00c;
const TYPE_PASS: u32 = 0x100;

/// Two samples of one disk. The averages per operation need both.
struct Sample {
    now: devstat::Device,
    before: Option<devstat::Device>,
}

/// How much a counter grew.
fn grown(now: u64, before: u64) -> u64 {
    now.saturating_sub(before)
}

impl Sample {
    /// What `per` computes from the two samples, when there are two.
    fn compared(&self, per: impl FnOnce(&devstat::Device, &devstat::Device) -> u64) -> Value {
        Value::or_absent(self.before.as_ref().map(|before| per(&self.now, before)))
    }

    /// Microseconds per operation of one kind.
    fn wait(&self, kind: usize) -> Value {
        self.compared(|now, before| {
            let time = grown(now.duration_us[kind], before.duration_us[kind]);
            let operations = grown(now.operations[kind], before.operations[kind]);
            time.checked_div(operations).unwrap_or(0)
        })
    }

    /// Bytes per operation of one kind.
    fn size(&self, kind: usize) -> Value {
        self.compared(|now, before| {
            let bytes = grown(now.bytes[kind], before.bytes[kind]);
            let operations = grown(now.operations[kind], before.operations[kind]);
            bytes.checked_div(operations).unwrap_or(0)
        })
    }

    /// Busy microseconds per operation.
    fn service(&self) -> Value {
        self.compared(|now, before| {
            let pairs = now.operations.iter().zip(&before.operations);
            let operations: u64 = pairs.map(|(now, before)| grown(*now, *before)).sum();
            let busy = grown(now.busy_us, before.busy_us);
            busy.checked_div(operations).unwrap_or(0)
        })
    }

    fn milliseconds(&self, kind: usize) -> Value {
        (self.now.duration_us[kind] / 1000).into()
    }
}

const fn of_disk(
    base: ChartDef<Sample>,
    option: &'static str,
    all: &'static str,
) -> ChartDef<Sample> {
    ChartDef {
        id: "{}",
        switch: Switch::OnDemand(all, Toggle::Auto),
        device_option: option,
        ..base
    }
}

macro_rules! option {
    ($base:expr, $name:literal) => {
        of_disk($base, $name, concat!($name, " for all disks"))
    };
}

static CHARTS: [ChartDef<Sample>; 10] = [
    option!(
        ChartDef {
            type_id: "disk",
            context: "disk.io",
            family: "io",
            title: "Disk I/O Bandwidth",
            units: "KiB/s",
            priority: 2000,
            dims: &[
                dim("reads")
                    .scale(1, 1024)
                    .incremental(|s: &Sample| s.now.bytes[READ].into()),
                dim("writes")
                    .scale(-1, 1024)
                    .incremental(|s: &Sample| s.now.bytes[WRITE].into()),
                dim("frees")
                    .scale(-1, 1024)
                    .incremental(|s: &Sample| s.now.bytes[FREE].into()),
            ],
            ..ChartDef::AREA
        },
        "bandwidth"
    ),
    option!(
        ChartDef {
            type_id: "disk_ops",
            context: "disk.ops",
            family: "ops",
            title: "Disk Completed I/O Operations",
            units: "operations/s",
            priority: 2010,
            dims: &[
                dim("reads").incremental(|s: &Sample| s.now.operations[READ].into()),
                dim("writes")
                    .scale(-1, 1)
                    .incremental(|s: &Sample| s.now.operations[WRITE].into()),
                dim("other").incremental(|s: &Sample| s.now.operations[NO_DATA].into()),
                dim("frees")
                    .scale(-1, 1)
                    .incremental(|s: &Sample| s.now.operations[FREE].into()),
            ],
            ..ChartDef::LINE
        },
        "operations"
    ),
    option!(
        ChartDef {
            type_id: "disk_qops",
            context: "disk.qops",
            family: "ops",
            title: "Disk Current I/O Operations",
            units: "operations",
            priority: 2015,
            dims: &[dim("operations").absolute(|s: &Sample| s.now.queued.into())],
            ..ChartDef::LINE
        },
        "queued operations"
    ),
    option!(
        ChartDef {
            type_id: "disk_util",
            context: "disk.util",
            family: "utilization",
            title: "Disk Utilization Time",
            units: "% of time working",
            priority: 2040,
            // milliseconds of each second, shown as percent
            dims: &[dim("utilization")
                .scale(1, 10)
                .incremental(|s: &Sample| (s.now.busy_us / 1000).into())],
            ..ChartDef::AREA
        },
        "utilization percentage"
    ),
    of_disk(
        ChartDef {
            type_id: "disk_busy",
            context: "disk.busy",
            family: "utilization",
            title: "Disk Busy Time",
            units: "milliseconds",
            priority: 2030,
            dims: &[dim("busy").incremental(|s: &Sample| (s.now.busy_us / 1000).into())],
            ..ChartDef::AREA
        },
        "utilization percentage",
        "utilization percentage for all disks",
    ),
    option!(
        ChartDef {
            type_id: "disk_backlog",
            context: "disk.backlog",
            family: "io",
            title: "Disk Backlog",
            units: "milliseconds",
            priority: 2020,
            dims: &[dim("backlog").incremental(|s: &Sample| {
                (s.now.duration_us.iter().sum::<u64>() / 1000).into()
            })],
            ..ChartDef::AREA
        },
        "backlog"
    ),
    option!(
        ChartDef {
            type_id: "disk_iotime",
            context: "disk.iotime",
            family: "io",
            title: "Disk Total I/O Time",
            units: "milliseconds/s",
            priority: 2090,
            dims: &[
                dim("reads").incremental(|s: &Sample| s.milliseconds(READ)),
                dim("writes")
                    .scale(-1, 1)
                    .incremental(|s: &Sample| s.milliseconds(WRITE)),
                dim("other").incremental(|s: &Sample| s.milliseconds(NO_DATA)),
                dim("frees")
                    .scale(-1, 1)
                    .incremental(|s: &Sample| s.milliseconds(FREE)),
            ],
            ..ChartDef::LINE
        },
        "i/o time"
    ),
    option!(
        ChartDef {
            type_id: "disk_await",
            context: "disk.await",
            family: "io",
            title: "Average Completed I/O Operation Time",
            units: "milliseconds/operation",
            priority: 2050,
            dims: &[
                dim("reads")
                    .scale(1, 1000)
                    .absolute(|s: &Sample| s.wait(READ)),
                dim("writes")
                    .scale(-1, 1000)
                    .absolute(|s: &Sample| s.wait(WRITE)),
                dim("other")
                    .scale(1, 1000)
                    .absolute(|s: &Sample| s.wait(NO_DATA)),
                dim("frees")
                    .scale(-1, 1000)
                    .absolute(|s: &Sample| s.wait(FREE)),
            ],
            ..ChartDef::LINE
        },
        "average completed i/o time"
    ),
    option!(
        ChartDef {
            type_id: "disk_avgsz",
            context: "disk.avgsz",
            family: "io",
            title: "Average Completed I/O Operation Bandwidth",
            units: "KiB/operation",
            priority: 2060,
            dims: &[
                dim("reads")
                    .scale(1, 1024)
                    .absolute(|s: &Sample| s.size(READ)),
                dim("writes")
                    .scale(-1, 1024)
                    .absolute(|s: &Sample| s.size(WRITE)),
                dim("frees")
                    .scale(-1, 1024)
                    .absolute(|s: &Sample| s.size(FREE)),
            ],
            ..ChartDef::AREA
        },
        "average completed i/o bandwidth"
    ),
    option!(
        ChartDef {
            type_id: "disk_svctm",
            context: "disk.svctm",
            family: "ops",
            title: "Average Service Time",
            units: "milliseconds/operation",
            priority: 2070,
            dims: &[dim("svctm").scale(1, 1000).absolute(Sample::service)],
            ..ChartDef::LINE
        },
        "average service time"
    ),
];

/// All disks together, in bytes.
#[derive(Clone, Copy, Default)]
struct Total {
    read: u64,
    written: u64,
}

static SYSTEM: [ChartDef<Total>; 1] = [ChartDef {
    type_id: "system",
    id: "io",
    family: "disk",
    title: "Disk I/O",
    units: "KiB/s",
    priority: 150,
    switch: Switch::OnDemand("total bandwidth for all disks", Toggle::Yes),
    dims: &[
        dim("in").incremental(|t: &Total| (t.read / 1024).into()),
        dim("out")
            .scale(-1, 1)
            .incremental(|t: &Total| (t.written / 1024).into()),
    ],
    ..ChartDef::AREA
}];

/// The sum grows by what each disk grew, so that it does not fall when a disk is gone.
#[derive(Default)]
struct Sum {
    total: Total,
    /// What was counted of each disk, by its number.
    counted: HashMap<u32, (u64, u64)>,
}

impl Sum {
    fn add<'a>(&mut self, disks: impl Iterator<Item = &'a devstat::Device>) -> Total {
        let mut counted = HashMap::with_capacity(self.counted.len());
        for disk in disks {
            let (read, written) = (disk.bytes[READ], disk.bytes[WRITE]);
            let before = self.counted.get(&disk.number).copied().unwrap_or_default();
            self.total.read = self.total.read.wrapping_add(grown(read, before.0));
            self.total.written = self.total.written.wrapping_add(grown(written, before.1));
            counted.insert(disk.number, (read, written));
        }
        self.counted = counted;
        self.total
    }
}

fn is_disk(device: &devstat::Device) -> bool {
    matches!(
        device.device_type & TYPE_MASK,
        TYPE_DIRECT | TYPE_STORAGE_ARRAY
    )
}

struct Disk {
    charts: Charts<Sample>,
    before: Option<devstat::Device>,
}

impl Device for Disk {
    fn gone(&mut self) {
        self.charts.obsolete();
    }
}

impl Disk {
    fn update(&mut self, cx: &Cx<'_>, now: devstat::Device) {
        // another device took the name
        if self.before.as_ref().is_some_and(|b| b.number != now.number) {
            self.before = None;
            self.charts.restart_rates();
        }
        let sample = Sample {
            now,
            before: self.before.take(),
        };
        self.charts.update(cx, &sample);
        self.before = Some(sample.now);
    }
}

struct Disks {
    env: Env,
    table: Table<Sample>,
    system: Charts<Total>,
    sum: Sum,
    disks: Devices<String, Disk>,
    new_disks: bool,
    pass_devices: bool,
    excluded: SimplePattern,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    if !devstat::devstat_is_known() {
        return Err(Failure::disable(
            "kern.devstat has a layout that is not known",
        ));
    }
    let options = env.options();
    let on = |name: &str| options.toggle(name, Toggle::Auto) != Toggle::No;
    let new_disks = on("enable new disks detected at runtime");
    let pass_devices = on("performance metrics for pass devices");
    let excluded = options.text("disable by default disks matching", "");
    Ok(Box::new(Disks {
        table: env.table(&CHARTS),
        system: env.table(&SYSTEM).charts(Instance::default()),
        sum: Sum::default(),
        disks: Devices::default(),
        new_disks,
        pass_devices,
        excluded: SimplePattern::new(excluded, Separators::Whitespace, PrefixMode::Exact, true),
        env: env.clone(),
    }))
}

impl Module for Disks {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let devices = devstat::devices()?;
        let total = self.sum.add(devices.iter().filter(|d| is_disk(d)));
        let Self {
            env,
            table,
            disks,
            new_disks,
            pass_devices,
            excluded,
            ..
        } = self;
        let shown =
            |d: &devstat::Device| is_disk(d) && (*pass_devices || d.device_type & TYPE_PASS == 0);
        disks.scan(|scan| {
            for device in devices.into_iter().filter(shown) {
                let name = device.name.as_str();
                let new = || {
                    let own = env.options().device(name);
                    let default = *new_disks && !excluded.matches(name);
                    let enabled = own.toggle("enabled", default.into()) != Toggle::No;
                    let table = if enabled {
                        table.for_device(&own)
                    } else {
                        table.all_off()
                    };
                    let instance = Instance::new(name).label("device", name);
                    Disk {
                        charts: table.charts(instance),
                        before: None,
                    }
                };
                scan.visit(name, new).update(cx, device);
            }
            Ok::<(), Failure>(())
        })?;
        self.system.update(cx, &total);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Rig;

    fn disk(number: u32, read: u64) -> devstat::Device {
        devstat::Device {
            number,
            bytes: [0, read, read / 2, 0],
            ..devstat::Device::default()
        }
    }

    #[test]
    fn the_total_does_not_fall_when_a_disk_is_gone() {
        let mut sum = Sum::default();
        assert_eq!(sum.add([disk(1, 100), disk(2, 1000)].iter()).read, 1100);
        assert_eq!(sum.add([disk(1, 160)].iter()).read, 1160);
        let total = sum.add([disk(1, 160), disk(3, 40)].iter());
        assert_eq!((total.read, total.written), (1200, 600));
    }

    #[test]
    fn the_averages_need_two_samples() {
        let mut now = disk(1, 3000);
        now.operations = [1, 4, 0, 0];
        now.duration_us = [0, 10_000, 0, 0];
        now.busy_us = 9_000;
        let mut sample = Sample { now, before: None };
        assert_eq!(sample.wait(READ), Value::Absent);
        sample.before = Some(disk(1, 1000));
        assert_eq!(sample.wait(READ), Value::Is(2500));
        assert_eq!(sample.wait(WRITE), Value::Is(0));
        assert_eq!(sample.size(READ), Value::Is(500));
        assert_eq!(sample.service(), Value::Is(1800));
    }

    #[test]
    fn the_disks_of_this_system_have_charts() {
        let options = [("plugin:freebsd:kern.devstat:cd0", "enabled", "no")];
        let mut rig = Rig::start(&MODULE, std::path::Path::new(""), options).unwrap();
        rig.collect().unwrap();
        rig.after(1).unwrap();
        let charts = rig.recorder.charts();
        let io = charts.values().find(|c| c.context == "disk.io").unwrap();
        assert_eq!(
            (io.plugin.as_str(), io.module.as_str()),
            ("freebsd.plugin", "devstat")
        );
        assert!(charts.values().any(|c| c.context == "disk.await"));
        assert!(charts.contains_key("system.io"));
    }
}
