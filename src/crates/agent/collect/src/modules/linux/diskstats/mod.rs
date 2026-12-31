// SPDX-License-Identifier: GPL-3.0-or-later
//! `/proc/diskstats`.

mod bcache;
mod charts;
mod config;
mod discover;
mod function;
#[cfg(test)]
mod tests;

use std::{array, sync::Arc};

pub use function::BlockDevicesTable;
pub(crate) use function::{HELP, Source};

use super::{mountinfo, proc_module};
use crate::{
    Charts, Cx, Device, Devices, Env, Failure, Instance, KeptFile, Module, ModuleDef, Reading,
    Separators, Setup, Start, Table,
    common::{DISK, Disk as Sample, SYSTEM_IO, SystemIo},
    number,
};
use nd_text::SimplePattern;

use bcache::{ALLOCATIONS, Allocations, Bcache, STATS, Stats};
use charts::{EXTRA, Extra};
use config::{Config, Wants};
use discover::{Kind, Naming, Paths, Probe};

pub(crate) const MODULE: ModuleDef = ModuleDef {
    on_end: Some(|shared| shared.block_devices.clear()),
    ..proc_module("/proc/diskstats", "diskstats", Start::Module(start))
};

const SECTOR: u64 = 512;

#[derive(Clone, Copy, Default)]
struct Discards {
    ios: u64,
    merged: u64,
    sectors: u64,
    ms: u64,
}

#[derive(Clone, Copy, Default)]
struct Flushes {
    ios: u64,
    ms: u64,
}

/// One line of the file.
#[derive(Clone, Copy, Default)]
struct Line {
    reads: u64,
    merged_reads: u64,
    read_sectors: u64,
    read_ms: u64,
    writes: u64,
    merged_writes: u64,
    written_sectors: u64,
    write_ms: u64,
    queued: u64,
    busy_ms: u64,
    backlog_ms: u64,
    /// Since Linux 4.18.
    discards: Option<Discards>,
    /// Since Linux 5.5.
    flushes: Option<Flushes>,
}

/// The device numbers, the name and the counters.
fn parse(text: &str) -> Option<((u64, u64), &str, Line)> {
    let mut words = [""; 20];
    let mut count = 0;
    for (place, word) in words.iter_mut().zip(Separators::SPACE.words(text)) {
        *place = word;
        count += 1;
    }
    if count < 14 {
        return None;
    }
    let [major, minor, name, rest @ ..] = words;
    let n = rest.map(number);
    let line = Line {
        reads: n[0],
        merged_reads: n[1],
        read_sectors: n[2],
        read_ms: n[3],
        writes: n[4],
        merged_writes: n[5],
        written_sectors: n[6],
        write_ms: n[7],
        queued: n[8],
        busy_ms: n[9],
        backlog_ms: n[10],
        discards: (count >= 18).then_some(Discards {
            ios: n[11],
            merged: n[12],
            sectors: n[13],
            ms: n[14],
        }),
        flushes: (count >= 20).then_some(Flushes {
            ios: n[15],
            ms: n[16],
        }),
    };
    Some(((number(major), number(minor)), name, line))
}

/// What grew, per what else grew. The kernel's milliseconds are 32 bits and wrap: nothing grew then.
fn per(now: u64, before: u64, operations: u64) -> f64 {
    if operations == 0 {
        0.0
    } else {
        now.saturating_sub(before) as f64 / operations as f64
    }
}

impl Wants {
    fn sample(self, line: &Line, before: Option<&Line>, update_every: u32) -> Sample {
        let mut sample = Sample {
            read_bytes: line.read_sectors.wrapping_mul(SECTOR),
            written_bytes: line.written_sectors.wrapping_mul(SECTOR),
            reads: line.reads,
            writes: line.writes,
            queued: line.queued,
            busy_ms: line.busy_ms,
            read_ms: line.read_ms,
            write_ms: line.write_ms,
            ..Sample::default()
        };
        let Some(before) = before else { return sample };
        let reads = line.reads.saturating_sub(before.reads);
        let writes = line.writes.saturating_sub(before.writes);
        let busy = line.busy_ms.saturating_sub(before.busy_ms);
        sample.utilization = (busy / (10 * u64::from(update_every.max(1)))).min(100);
        if self.io_time && self.operations {
            sample.await_ms = Some((
                per(line.read_ms, before.read_ms, reads),
                per(line.write_ms, before.write_ms, writes),
            ));
        }
        if self.io && self.operations {
            let size = |now: u64, before: u64, operations: u64| {
                let sectors = now.saturating_sub(before).checked_div(operations);
                sectors.unwrap_or(0).saturating_mul(SECTOR)
            };
            sample.average_bytes = Some((
                size(line.read_sectors, before.read_sectors, reads),
                size(line.written_sectors, before.written_sectors, writes),
            ));
        }
        if self.utilization && self.operations {
            sample.service_ms = Some(per(line.busy_ms, before.busy_ms, reads + writes));
        }
        sample
    }

    fn extra(self, line: &Line, before: Option<&Line>) -> Extra {
        let discards = line.discards.filter(|_| self.extended);
        let flushes = line.flushes.filter(|_| discards.is_some());
        let mut extra = Extra {
            discarded_sectors: discards.filter(|_| self.io).map(|d| d.sectors),
            discards: discards.filter(|_| self.operations).map(|d| d.ios),
            flushes: flushes.filter(|_| self.operations).map(|f| f.ios),
            backlog_ms: self.backlog.then_some(line.backlog_ms),
            merged: self
                .merged
                .then_some((line.merged_reads, line.merged_writes)),
            merged_discards: discards.filter(|_| self.merged).map(|d| d.merged),
            discard_ms: discards.filter(|_| self.io_time).map(|d| d.ms),
            flush_ms: flushes.filter(|_| self.io_time).map(|f| f.ms),
            ..Extra::default()
        };
        let Some(before) = before else { return extra };
        let (Some(now), Some(then)) = (discards, before.discards) else {
            return extra;
        };
        let count = now.ios.saturating_sub(then.ios);
        if self.io_time && self.operations {
            extra.discard_await_ms = Some(per(now.ms, then.ms, count));
            if let (Some(now), Some(then)) = (flushes, before.flushes) {
                let count = now.ios.saturating_sub(then.ios);
                extra.flush_await_ms = Some(per(now.ms, then.ms, count));
            }
        }
        if self.io && self.operations {
            let sectors = now.sectors.saturating_sub(then.sectors);
            extra.discard_average_sectors = Some(sectors.checked_div(count).unwrap_or(0));
        }
        extra
    }
}

struct Disk {
    setup: Arc<Setup>,
    /// The name of the kernel.
    disk: String,
    device: (u64, u64),
    kind: Kind,
    wants: Wants,
    excluded: bool,
    by_id: Option<String>,
    model: Option<String>,
    serial: Option<String>,
    common: Charts<Sample>,
    extra: Charts<Extra>,
    bcache: Option<Box<Bcache>>,
    before: Option<Line>,
    samples: u64,
}

impl Device for Disk {
    fn gone(&mut self) {
        self.setup.shared.block_devices.remove(&self.disk);
        self.common.obsolete();
        self.extra.obsolete();
        if let Some(bcache) = &mut self.bcache {
            bcache.obsolete();
        }
    }
}

struct Tables {
    common: Table<Sample>,
    extra: Table<Extra>,
    stats: Table<Stats>,
    allocations: Table<Allocations>,
}

/// The mounts, read again only for a disk that they do not have, and at most once in each pass.
struct Mounts {
    env: Env,
    all: Vec<mountinfo::Mount>,
    fresh: bool,
}

impl Mounts {
    fn point_of(&mut self, (major, minor): (u64, u64), disk: &str) -> Option<String> {
        let find = |all: &[mountinfo::Mount]| {
            all.iter()
                .find(|m| {
                    u64::from(m.major) == major
                        && u64::from(m.minor) == minor
                        && m.source_name() == disk
                })
                .map(|m| m.point.clone())
        };
        find(&self.all).or_else(|| {
            if std::mem::replace(&mut self.fresh, true) {
                return None;
            }
            self.all = mountinfo::read(&self.env).unwrap_or_default();
            find(&self.all)
        })
    }
}

struct Finder {
    naming: Naming,
    config: Config,
    tables: Tables,
    mounts: Mounts,
}

impl Finder {
    fn disk(&mut self, device: (u64, u64), disk: &str) -> Disk {
        let found = self.naming.discover(device, disk);
        let mount_point = self.mounts.point_of(device, disk);
        let decision = self.config.decide(
            &found.name,
            disk,
            device.0,
            found.kind,
            found.bcache.is_some(),
        );
        let text = |value: &Option<String>| value.clone().unwrap_or_default();
        let instance = Instance::new(found.chart_id)
            .name(found.name.clone())
            .family(mount_point.clone().unwrap_or_else(|| found.name.clone()))
            .label("device", found.name.clone())
            .label("mount_point", text(&mount_point))
            .label("id", text(&found.by_id))
            .label("model", text(&found.model))
            .label("serial", text(&found.serial))
            .label("device_type", found.kind.name());
        let tables = &self.tables;
        let mut common = if decision.enabled && decision.performance {
            tables.common.clone()
        } else {
            tables.common.all_off()
        };
        if decision.enabled {
            common = common.for_device(&decision.section);
        }
        let bcache = found.bcache.filter(|_| decision.wants.bcache).map(|dir| {
            Box::new(Bcache::new(
                &dir,
                self.config.bcache_priority_every,
                &tables.stats,
                &tables.allocations,
                &instance,
            ))
        });
        Disk {
            setup: self.mounts.env.setup.clone(),
            disk: disk.into(),
            device,
            kind: found.kind,
            wants: decision.wants,
            excluded: decision.excluded,
            by_id: found.by_id,
            model: found.model,
            serial: found.serial,
            common: common.charts(instance.clone()),
            extra: tables.extra.charts(instance),
            bcache,
            before: None,
            samples: 0,
        }
    }
}

impl Disk {
    fn source(&self, disk: &str) -> Source {
        let readings: [Reading; 13] = array::from_fn(|at| {
            let Some((context, dimension)) = function::DIMENSIONS.get(at) else {
                return Reading::NONE;
            };
            if *context == "disk.backlog" {
                self.extra.reading(context, dimension)
            } else {
                self.common.reading(context, dimension)
            }
        });
        Source {
            device: disk.into(),
            kind: self.kind.name(),
            id: self.by_id.clone(),
            model: self.model.clone(),
            serial: self.serial.clone(),
            readings,
        }
    }
}

struct Diskstats {
    file: KeptFile,
    finder: Finder,
    disks: Devices<String, Disk>,
    system: Charts<SystemIo>,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    start_with(env, discover::block_device)
}

fn start_with(env: &Env, probe: Probe) -> Result<Box<dyn Module>, Failure> {
    let config = Config::read(env);
    let options = env.options();
    let naming = Naming {
        paths: Paths::read(env),
        by_id: options.boolean("name disks by id", false),
        preferred: SimplePattern::words(options.text("preferred disk ids", "*")),
        probe,
    };
    let tables = Tables {
        common: env.table(&DISK),
        extra: env.table(&EXTRA),
        stats: env.table(&STATS),
        allocations: env.table(&ALLOCATIONS),
    };
    let file = KeptFile::open(env.path("filename to monitor", "/proc/diskstats"))?;
    Ok(Box::new(Diskstats {
        file,
        finder: Finder {
            naming,
            config,
            tables,
            mounts: Mounts {
                env: env.clone(),
                all: Vec::new(),
                fresh: false,
            },
        },
        disks: Devices::default(),
        system: env.table(&SYSTEM_IO).charts(Instance::default()),
    }))
}

impl Module for Diskstats {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let Self {
            file,
            finder,
            disks,
            system,
        } = self;
        finder.mounts.fresh = false;
        let mut io = SystemIo::default();
        disks.scan(|disks| {
            let text = file.read()?;
            if !finder.config.remove_charts {
                disks.keep_all();
            }
            for (device, name, line) in text.lines().filter_map(parse) {
                let disk = disks.visit(name, || finder.disk(device, name));
                if disk.device != device {
                    disk.gone();
                    *disk = finder.disk(device, name);
                }
                // of the physical disks, also those that are not charted
                if disk.kind == Kind::Physical {
                    io.read_bytes = io
                        .read_bytes
                        .wrapping_add(line.read_sectors * SECTOR / 1024 * 1024);
                    io.written_bytes = io
                        .written_bytes
                        .wrapping_add(line.written_sectors * SECTOR / 1024 * 1024);
                }
                let wants = disk.wants;
                let before = disk.before.replace(line);
                let sample = wants.sample(&line, before.as_ref(), cx.tick.update_every);
                disk.common.update(cx, &sample);
                disk.extra.update(cx, &wants.extra(&line, before.as_ref()));
                if let Some(bcache) = &mut disk.bcache {
                    bcache.update(cx);
                }
                disk.samples += 1;
                // the averages exist from the second sample; later the charts may have been made again
                if !disk.excluded && (disk.samples <= 2 || disk.samples % 60 == 0) {
                    let published = &finder.mounts.env.setup.shared.block_devices;
                    published.put(name, disk.source(name));
                }
            }
            Ok::<_, Failure>(())
        })?;
        if finder.config.system_io() {
            system.update(cx, &io);
        }
        Ok(())
    }
}
