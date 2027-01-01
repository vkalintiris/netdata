// SPDX-License-Identifier: GPL-3.0-or-later
//! The health of NVMe drives, from their SMART logs. Now and then the drives are looked up in the registry of devices; at
//! each sample each of them is read, and its log becomes the values of its charts ([`KINDS`]).

use std::io;

use nd_sys::macos::nvme::Smart;
use nd_sys::macos::{iokit, nvme as smart};

use super::macos_module;
use crate::{
    ChartDef, Cx, Device, Devices, DynChart, DynTable, Env, Every, Failure, Instance, Module,
    ModuleDef, Start, Value, dyn_dim,
};

pub(super) const MODULE: ModuleDef = ModuleDef {
    own_section: "plugin:macos:nvme_smart",
    // a drive answers for itself, and may take long
    thread: "P[macos nvme]",
    ..macos_module("nvme smart", "nvme", "nvme_smart", Start::Module(start))
};

const SAMPLE_EVERY: u32 = 10;
const DISCOVERY_EVERY: u32 = 300;
/// The most drives with charts.
const DRIVES_MAX: usize = 32;
/// After this many failed reads the charts of a drive end.
const FAILURES_MAX: u32 = 3;

/// What asks the system.
trait Source: Send {
    type Drive: Send;
    /// The drives there are, each with a number that no other has.
    fn drives(&mut self) -> io::Result<Vec<(u64, Self::Drive)>>;
    fn read(&mut self, drive: &Self::Drive) -> io::Result<Smart>;
    fn model(&mut self, drive: &Self::Drive) -> Option<String>;
}

struct IoKit;

impl Source for IoKit {
    type Drive = iokit::Entry;

    fn drives(&mut self) -> io::Result<Vec<(u64, iokit::Entry)>> {
        let found = smart::drives()?.into_iter();
        Ok(found.filter_map(|d| Some((d.id()?, d))).collect())
    }

    fn read(&mut self, drive: &iokit::Entry) -> io::Result<Smart> {
        smart::read(drive)
    }

    fn model(&mut self, drive: &iokit::Entry) -> Option<String> {
        smart::model(drive).ok().filter(|model| !model.is_empty())
    }
}

/// A counter of 128 bits times its unit, as large as a sample can be.
fn saturated(count: u128, unit: u128) -> Value {
    let value = count.saturating_mul(unit);
    Value::Is(i64::try_from(value).unwrap_or(i64::MAX))
}

fn warning(smart: &Smart, bit: u8) -> Value {
    Value::Is(i64::from(smart.critical_warning >> bit & 1))
}

struct Dimension {
    /// The id is `device_nvme0_` and this.
    id: &'static str,
    name: &'static str,
    get: fn(&Smart) -> Value,
}

const fn dimension(id: &'static str, name: &'static str, get: fn(&Smart) -> Value) -> Dimension {
    Dimension { id, name, get }
}

/// One chart of each drive.
struct Kind {
    chart: ChartDef<()>,
    /// Counters are shown per second.
    is_rate: bool,
    /// The second dimension is shown below zero.
    is_mirrored: bool,
    dimensions: &'static [Dimension],
}

macro_rules! kind {
    ($id:literal, $context:literal, $family:literal, $title:literal, $units:literal, $priority:literal, $dims:expr) => {
        Kind {
            chart: ChartDef {
                type_id: "nvme",
                id: concat!("device_{}_", $id),
                context: concat!("nvme.device_", $context),
                family: $family,
                title: $title,
                units: $units,
                priority: $priority,
                ..ChartDef::LINE
            },
            is_rate: false,
            is_mirrored: false,
            dimensions: $dims,
        }
    };
}

static KINDS: [Kind; 10] = [
    kind!(
        "estimated_endurance_perc",
        "estimated_endurance_perc",
        "endurance",
        "Estimated endurance",
        "percentage",
        2051,
        &[dimension("percentage_used", "used", |s| Value::Is(
            s.percentage_used.into()
        ))]
    ),
    kind!(
        "available_spare_perc",
        "available_spare_perc",
        "spare",
        "Remaining spare capacity",
        "percentage",
        2052,
        &[dimension("available_spare", "spare", |s| Value::Is(
            s.available_spare.into()
        ))]
    ),
    kind!(
        "temperature",
        "composite_temperature",
        "temperature",
        "Composite temperature",
        "celsius",
        2053,
        &[dimension("temperature", "temperature", |s| {
            match s.temperature_kelvin {
                0 => Value::Absent,
                kelvin => Value::Is(i64::from(kelvin) - 273),
            }
        })]
    ),
    Kind {
        is_mirrored: true,
        chart: ChartDef {
            type_id: "nvme",
            id: "device_{}_io_transferred_count",
            context: "nvme.device_io_transferred_count",
            family: "transferred data",
            title: "Amount of data transferred to and from device",
            units: "bytes",
            priority: 2054,
            ..ChartDef::AREA
        },
        is_rate: false,
        dimensions: &[
            dimension("data_units_read", "read", |s| {
                saturated(s.data_units_read, 512_000)
            }),
            dimension("data_units_written", "written", |s| {
                saturated(s.data_units_written, 512_000)
            }),
        ],
    },
    kind!(
        "power_cycles_count",
        "power_cycles_count",
        "power cycles",
        "Power cycles",
        "cycles",
        2055,
        &[dimension("power_cycles", "power", |s| saturated(
            s.power_cycles,
            1
        ))]
    ),
    kind!(
        "power_on_time",
        "power_on_time",
        "power-on time",
        "Power-on time",
        "seconds",
        2056,
        &[dimension("power_on_time", "power-on", |s| saturated(
            s.power_on_hours,
            3600
        ))]
    ),
    kind!(
        "unsafe_shutdowns_count",
        "unsafe_shutdowns_count",
        "shutdowns",
        "Unsafe shutdowns",
        "shutdowns",
        2057,
        &[dimension("unsafe_shutdowns", "unsafe", |s| saturated(
            s.unsafe_shutdowns,
            1
        ))]
    ),
    kind!(
        "critical_warnings_state",
        "critical_warnings_state",
        "critical warnings",
        "Critical warnings state",
        "state",
        2058,
        &[
            dimension("critical_warning_available_spare", "available_spare", |s| {
                warning(s, 0)
            }),
            dimension("critical_warning_temp_threshold", "temp_threshold", |s| {
                warning(s, 1)
            }),
            dimension(
                "critical_warning_nvm_subsystem_reliability",
                "nvm_subsystem_reliability",
                |s| warning(s, 2)
            ),
            dimension("critical_warning_read_only", "read_only", |s| warning(s, 3)),
            dimension(
                "critical_warning_volatile_mem_backup_failed",
                "volatile_mem_backup_failed",
                |s| warning(s, 4)
            ),
            dimension(
                "critical_warning_persistent_memory_read_only",
                "persistent_memory_read_only",
                |s| warning(s, 5)
            ),
        ]
    ),
    Kind {
        is_rate: true,
        ..kind!(
            "media_errors_rate",
            "media_errors_rate",
            "media errors",
            "Media and data integrity errors",
            "errors/s",
            2059,
            &[dimension("media_errors", "media", |s| saturated(
                s.media_errors,
                1
            ))]
        )
    },
    Kind {
        is_rate: true,
        ..kind!(
            "error_log_entries_rate",
            "error_log_entries_rate",
            "error log",
            "Error log entries",
            "entries/s",
            2060,
            &[dimension("num_err_log_entries", "error_log", |s| {
                saturated(s.error_log_entries, 1)
            })]
        )
    },
];

/// A drive with charts.
struct Drive<D> {
    handle: D,
    /// `nvme0`: in the order in which the drives were found.
    name: String,
    charts: Vec<DynChart>,
    failures: u32,
}

impl<D> Drive<D> {
    fn update(&mut self, cx: &Cx<'_>, smart: &Smart) {
        for (kind, chart) in KINDS.iter().zip(&mut self.charts) {
            let name = &self.name;
            let ids: Vec<String> = kind
                .dimensions
                .iter()
                .map(|d| format!("device_{name}_{}", d.id))
                .collect();
            let dimensions = kind.dimensions.iter().zip(&ids).enumerate();
            chart.update(
                cx,
                dimensions.map(|(at, (dimension, id))| {
                    let multiplier = if kind.is_mirrored && at == 1 { -1 } else { 1 };
                    let dim = dyn_dim(id).named(dimension.name).scale(multiplier, 1);
                    let value = (dimension.get)(smart);
                    if kind.is_rate {
                        dim.incremental(value)
                    } else {
                        dim.absolute(value)
                    }
                }),
            );
        }
    }
}

impl<D> Device for Drive<D> {
    fn gone(&mut self) {
        self.charts.iter_mut().for_each(DynChart::obsolete);
    }
}

struct Nvme<S: Source> {
    source: S,
    tables: Vec<DynTable>,
    /// By their numbers. None until a drive was read.
    drives: Devices<u64, Option<Drive<S::Drive>>>,
    found: usize,
    sample_every: u32,
    discovery: Every,
    discovery_every: u32,
    /// What was said in the log once.
    said_no_list: bool,
    said_none: bool,
    said_unreadable: bool,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    start_with(env, IoKit)
}

fn start_with<S: Source + 'static>(env: &Env, source: S) -> Result<Box<dyn Module>, Failure> {
    let options = env.options();
    let sample_every = options.interval("sample every", SAMPLE_EVERY, SAMPLE_EVERY);
    let discovery_every = options.interval("discovery every", DISCOVERY_EVERY, sample_every);
    Ok(Box::new(Nvme {
        source,
        tables: KINDS.iter().map(|kind| env.dynamic(&kind.chart)).collect(),
        drives: Devices::default(),
        found: 0,
        sample_every,
        discovery: Every::new(discovery_every),
        discovery_every,
        said_no_list: false,
        said_none: false,
        said_unreadable: false,
    }))
}

impl<S: Source> Nvme<S> {
    /// Finds the drives. One that is new gets charts when it can be read.
    fn discover(&mut self) {
        let list = match self.source.drives() {
            Ok(list) => list,
            Err(error) => {
                if !std::mem::replace(&mut self.said_no_list, true) {
                    tracing::error!("cannot look for NVMe drives in the registry: {error}");
                }
                return;
            }
        };
        if list.is_empty()
            && self.drives.is_empty()
            && !std::mem::replace(&mut self.said_none, true)
        {
            tracing::info!("no NVMe drive with SMART data: no charts of NVMe health");
        }
        let mut with_charts = self
            .drives
            .iter()
            .filter(|(_, drive)| drive.is_some())
            .count();
        let Self {
            source,
            tables,
            drives,
            found,
            said_unreadable,
            ..
        } = self;
        let scanned = drives.scan(|scan| {
            for (number, handle) in list {
                let drive = scan.visit(&number, || None);
                if drive.is_some() || with_charts >= DRIVES_MAX {
                    continue;
                }
                if let Err(error) = source.read(&handle) {
                    if !std::mem::replace(said_unreadable, true) {
                        tracing::error!("an NVMe drive does not give its SMART data: {error}");
                    }
                    continue;
                }
                let name = format!("nvme{found}");
                *found += 1;
                with_charts += 1;
                let model = source.model(&handle);
                let instance = Instance::new(&name)
                    .label("device", &name)
                    .label("model_number", model.as_deref().unwrap_or("unknown"))
                    .label("source", "iokit");
                let charts = tables.iter().map(|t| t.chart(instance.clone())).collect();
                *drive = Some(Drive {
                    handle,
                    name,
                    charts,
                    failures: 0,
                });
            }
            Ok::<(), Failure>(())
        });
        debug_assert!(scanned.is_ok());
    }
}

impl<S: Source> Module for Nvme<S> {
    fn every(&self) -> u32 {
        self.sample_every
    }

    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        if self.discovery.due(&cx.tick) {
            self.discover();
        }
        let Self { source, drives, .. } = self;
        let mut has_lost_one = false;
        for drive in drives.values_mut().flatten() {
            match source.read(&drive.handle) {
                Ok(smart) => {
                    drive.failures = 0;
                    drive.update(cx, &smart);
                }
                Err(error) => {
                    drive.failures = drive.failures.saturating_add(1);
                    if drive.failures == FAILURES_MAX {
                        tracing::warn!("cannot read the SMART data of {}: {error}", drive.name);
                        drive.gone();
                        has_lost_one = true;
                    }
                }
            }
        }
        // it may be in the registry anew
        if has_lost_one {
            self.discovery = Every::new(self.discovery_every);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::Rig;

    type Answers = Vec<(u64, Option<Smart>)>;

    /// The drives of a test: their numbers, and what a read of them gives.
    #[derive(Clone, Default)]
    struct Fake(Arc<Mutex<Answers>>);

    impl Source for Fake {
        type Drive = u64;

        fn drives(&mut self) -> io::Result<Vec<(u64, u64)>> {
            Ok(self.0.lock().unwrap().iter().map(|d| (d.0, d.0)).collect())
        }

        fn read(&mut self, drive: &u64) -> io::Result<Smart> {
            let all = self.0.lock().unwrap();
            let found = all.iter().find(|d| d.0 == *drive).and_then(|d| d.1);
            found.ok_or_else(|| io::Error::other("no answer"))
        }

        fn model(&mut self, _: &u64) -> Option<String> {
            Some("Model".to_owned())
        }
    }

    const SMART: Smart = Smart {
        critical_warning: 0b10,
        temperature_kelvin: 307,
        available_spare: 100,
        percentage_used: 3,
        data_units_read: 2,
        data_units_written: u128::MAX,
        power_cycles: 5,
        power_on_hours: 2,
        unsafe_shutdowns: 1,
        media_errors: 0,
        error_log_entries: 0,
    };

    #[test]
    fn drives_come_fail_and_go() {
        let fake = Fake::default();
        *fake.0.lock().unwrap() = vec![(7, None), (8, Some(SMART))];
        let source = fake.clone();
        let none: [(&str, &str, &str); 0] = [];
        let mut rig = Rig::start_with(&MODULE, std::path::Path::new(""), none, |env| {
            start_with(env, source)
        })
        .unwrap();
        rig.collect().unwrap();

        let charts = rig.recorder.charts();
        assert_eq!(charts.len(), KINDS.len());
        let value = |id: &str, at: usize| charts[id].dimensions[at].value;
        let temperature = &charts["nvme.device_nvme0_temperature"];
        assert_eq!(temperature.context, "nvme.device_composite_temperature");
        assert_eq!(temperature.dimensions[0].id, "device_nvme0_temperature");
        assert_eq!(value("nvme.device_nvme0_temperature", 0), Some(34));
        let moved = "nvme.device_nvme0_io_transferred_count";
        assert_eq!(
            (value(moved, 0), value(moved, 1)),
            (Some(1_024_000), Some(i64::MAX))
        );
        assert_eq!(charts[moved].dimensions[1].multiplier, -1);
        let warnings = "nvme.device_nvme0_critical_warnings_state";
        assert_eq!((value(warnings, 0), value(warnings, 1)), (Some(0), Some(1)));

        // the charts end after three failed reads, and come back with the same name
        let temperature = "nvme.device_nvme0_temperature";
        fake.0.lock().unwrap()[1].1 = None;
        for round in 1..=3 {
            rig.after(10).unwrap();
            assert_eq!(rig.recorder.charts()[temperature].obsolete, round == 3);
        }
        fake.0.lock().unwrap()[1].1 = Some(SMART);
        rig.after(10).unwrap();
        assert!(!rig.recorder.charts()[temperature].obsolete);

        fake.0.lock().unwrap().clear();
        rig.after(300).unwrap();
        assert!(rig.recorder.charts().values().all(|chart| chart.obsolete));
    }
}
