// SPDX-License-Identifier: GPL-3.0-or-later
//! `/sys/class/power_supply`: batteries. A supply without `capacity` and `power_now`, as a mains adapter, is not shown.

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use nd_base::Algorithm;

use crate::{
    Attribute, ChartDef, Charts, Cx, Device, Devices, DimensionSpec, DynChart, DynDim, DynTable,
    Env, Failure, Instance, Module, ModuleDef, Start, Table, common, dim, number,
};

pub(super) const MODULE: ModuleDef = ModuleDef::proc(
    "/sys/class/power_supply",
    "power_supply",
    Start::Module(start),
);

/// With more files than this, none is kept open unless the user wants it.
const MANY_FILES: usize = 32;

static CAPACITY: [ChartDef<i64>; 1] = [common::power_supply(
    "capacity",
    "powersupply_capacity",
    "powersupply.capacity",
    "Battery capacity",
    "percentage",
    9500,
    &[dim("capacity").absolute(|value: &i64| (*value).into())],
)];
static POWER: [ChartDef<i64>; 1] = [common::power_supply(
    "power",
    "powersupply_power",
    "powersupply.power",
    "Battery power",
    "W",
    9501,
    &[dim("power")
        .scale(1, 1_000_000)
        .absolute(|value: &i64| (*value).into())],
)];

/// A property with several values, each in a file of its own.
struct Property {
    option: &'static str,
    name: &'static str,
    /// In the order of the dimensions.
    values: [&'static str; 5],
    /// The greatest and the least value, which is shown as zero when only the greatest is there.
    full: &'static str,
    empty: &'static str,
    chart: ChartDef<()>,
}

const fn chart(
    type_id: &'static str,
    context: &'static str,
    family: &'static str,
    title: &'static str,
    units: &'static str,
    priority: i32,
) -> ChartDef<()> {
    ChartDef {
        type_id,
        id: "{}",
        context,
        family,
        title,
        units,
        priority,
        ..ChartDef::LINE
    }
}

static PROPERTIES: [Property; 3] = [
    Property {
        option: "battery charge",
        name: "charge",
        values: ["full_design", "full", "now", "empty", "empty_design"],
        full: "full",
        empty: "empty",
        chart: chart(
            "powersupply_charge",
            "powersupply.charge",
            "charge",
            "Battery charge",
            "Ah",
            9502,
        ),
    },
    Property {
        option: "battery energy",
        name: "energy",
        values: ["full_design", "full", "now", "empty", "empty_design"],
        full: "full",
        empty: "empty",
        chart: chart(
            "powersupply_energy",
            "powersupply.energy",
            "energy",
            "Battery energy",
            "Wh",
            9503,
        ),
    },
    Property {
        option: "power supply voltage",
        name: "voltage",
        values: ["max_design", "max", "now", "min", "min_design"],
        full: "max",
        empty: "min",
        chart: chart(
            "powersupply_voltage",
            "powersupply.voltage",
            "voltage",
            "Power supply voltage",
            "V",
            9504,
        ),
    },
];

/// The number of a file; None when it cannot be read or is empty.
fn value(file: &mut Attribute, now: Duration) -> Option<u64> {
    file.read(now, |text| (!text.is_empty()).then(|| number(text)))
        .flatten()
}

/// The value of a chart with one file.
struct Single {
    file: Attribute,
    charts: Charts<i64>,
}

impl Single {
    fn read(&mut self, now: Duration) -> Option<i64> {
        value(&mut self.file, now).map(u64::cast_signed)
    }
}

struct Values {
    /// None is the dimension that is always zero.
    files: Vec<(&'static str, Option<Attribute>)>,
    read: Vec<i64>,
    chart: DynChart,
}

impl Values {
    fn read(&mut self, now: Duration) -> Option<()> {
        self.read.clear();
        for (_, file) in &mut self.files {
            let read = match file {
                Some(file) => value(file, now)?,
                None => 0,
            };
            self.read.push(read.cast_signed());
        }
        Some(())
    }
    fn update(&mut self, cx: &Cx<'_>) {
        let dims = self
            .files
            .iter()
            .zip(&self.read)
            .map(|((name, _), value)| DynDim {
                spec: DimensionSpec {
                    id: name,
                    name: "",
                    algorithm: Algorithm::Absolute,
                    multiplier: 1,
                    divisor: 1_000_000,
                    hidden: false,
                },
                value: (*value).into(),
            });
        self.chart.update(cx, dims);
    }
}

/// What is read of one supply.
struct Supply {
    capacity: Option<Single>,
    power: Option<Single>,
    properties: Vec<Values>,
    keep: bool,
}

impl Supply {
    fn files(&self) -> usize {
        let single = usize::from(self.capacity.is_some()) + usize::from(self.power.is_some());
        let of_property =
            |values: &Values| values.files.iter().filter(|(_, f)| f.is_some()).count();
        single + self.properties.iter().map(of_property).sum::<usize>()
    }

    /// Opens the files again when it changes.
    fn keep_open(&mut self, keep: bool) {
        if self.keep == keep {
            return;
        }
        self.keep = keep;
        let again = |file: &mut Attribute| *file = Attribute::new(file.path()).keep_open(keep);
        let singles = self.capacity.iter_mut().chain(&mut self.power);
        singles.for_each(|single| again(&mut single.file));
        for values in &mut self.properties {
            values
                .files
                .iter_mut()
                .filter_map(|(_, f)| f.as_mut())
                .for_each(again);
        }
    }

    /// False when it must be looked at again: a property that cannot be read, or neither capacity nor power.
    fn collect(&mut self, cx: &Cx<'_>) -> bool {
        let now = cx.tick.uptime;
        let capacity = self.capacity.as_mut().and_then(|single| single.read(now));
        let power = self.power.as_mut().and_then(|single| single.read(now));
        if capacity.is_none() && power.is_none() {
            return false;
        }
        if self
            .properties
            .iter_mut()
            .any(|values| values.read(now).is_none())
        {
            return false;
        }
        for (single, value) in [(&mut self.capacity, capacity), (&mut self.power, power)] {
            if let (Some(single), Some(value)) = (single, value) {
                single.charts.update(cx, &value);
            }
        }
        self.properties
            .iter_mut()
            .for_each(|values| values.update(cx));
        true
    }

    fn obsolete(&mut self) {
        let singles = self.capacity.iter_mut().chain(&mut self.power);
        singles.for_each(|single| single.charts.obsolete());
        self.properties
            .iter_mut()
            .for_each(|values| values.chart.obsolete());
    }
}

impl Device for Option<Supply> {
    fn gone(&mut self) {
        if let Some(supply) = self {
            supply.obsolete();
        }
    }
}

/// What the options ask for.
struct Wanted {
    capacity: Option<Table<i64>>,
    power: Option<Table<i64>>,
    properties: Vec<(&'static Property, DynTable)>,
}

impl Wanted {
    fn supply(&self, dir: &Path, name: &str, keep: bool) -> Supply {
        let instance = Instance::new(name).label("device", name);
        let file = |name: &str| {
            let path = dir.join(name);
            path.exists().then(|| Attribute::new(path).keep_open(keep))
        };
        let single = |table: &Option<Table<i64>>, name: &str| {
            let table = table.as_ref()?;
            Some(Single {
                file: file(name)?,
                charts: table.charts(instance.clone()),
            })
        };
        let property = |(property, table): &(&'static Property, DynTable)| {
            let mut files: Vec<_> = property
                .values
                .iter()
                .filter_map(|value| {
                    let file = file(&format!("{}_{value}", property.name))?;
                    Some((*value, Some(file)))
                })
                .collect();
            if files.is_empty() {
                return None;
            }
            let has = |wanted: &str| files.iter().any(|(value, _)| *value == wanted);
            if has(property.full) && !has(property.empty) {
                files.insert(0, (property.empty, None));
            }
            Some(Values {
                files,
                read: Vec::new(),
                chart: table.chart(instance.clone()),
            })
        };
        Supply {
            capacity: single(&self.capacity, "capacity"),
            power: single(&self.power, "power_now"),
            properties: self.properties.iter().filter_map(property).collect(),
            keep,
        }
    }
}

struct PowerSupply {
    path: PathBuf,
    wanted: Wanted,
    /// None decides by the number of files.
    keep_open: Option<bool>,
    keep: bool,
    supplies: Devices<String, Option<Supply>>,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let options = env.options();
    let capacity = options.boolean("battery capacity", true);
    let power = options.boolean("battery power", true);
    let properties: Vec<_> = PROPERTIES
        .iter()
        .filter(|property| options.boolean(property.option, false))
        .collect();
    let keep_open = match options.toggle("keep files open", crate::Toggle::Auto) {
        crate::Toggle::Auto => None,
        toggle => Some(toggle == crate::Toggle::Yes),
    };
    let path = env.path("directory to monitor", "/sys/class/power_supply");
    fs::read_dir(&path).map_err(Failure::disable)?;
    Ok(Box::new(PowerSupply {
        wanted: Wanted {
            capacity: capacity.then(|| env.table(&CAPACITY)),
            power: power.then(|| env.table(&POWER)),
            properties: properties
                .into_iter()
                .map(|property| (property, env.dynamic(&property.chart)))
                .collect(),
        },
        keep_open,
        keep: keep_open.unwrap_or(false),
        path,
        supplies: Devices::default(),
    }))
}

impl Module for PowerSupply {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let Self {
            path,
            wanted,
            keep_open,
            keep,
            supplies,
        } = self;
        let entries = fs::read_dir(&*path).map_err(Failure::disable)?;
        let mut files = 0;
        supplies.scan(|supplies| {
            for entry in entries.flatten() {
                let kind = entry.file_type();
                if !kind.is_ok_and(|kind| kind.is_dir() || kind.is_symlink()) {
                    continue;
                }
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                let slot = supplies.visit(name.as_str(), || None);
                let supply =
                    slot.get_or_insert_with(|| wanted.supply(&path.join(&name), &name, *keep));
                supply.keep_open(*keep);
                if supply.collect(cx) {
                    files += supply.files();
                } else {
                    slot.gone();
                    *slot = None;
                }
            }
            Ok::<_, Failure>(())
        })?;
        *keep = keep_open.unwrap_or(files <= MANY_FILES);
        Ok(())
    }
}
