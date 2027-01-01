// SPDX-License-Identifier: GPL-3.0-or-later
//! The sensors of the Mac, from the system management controller (SMC) and from IOHID.
//!
//! There can be hundreds, so by default there are only summaries: how many temperatures are in each band, and for each part
//! of the machine its temperatures and the sum of its power. Options give each sensor a chart, and the Function `sensors`
//! shows all. Each has some texts ([`Seen`]) that [`kind`] makes from its name.
//!
//! At each pass [`system`] reads a source, and each of its values becomes a [`Seen`]. [`Sensors::pass`] keeps for each
//! sensor what outlives a pass ([`Known`]): its chart and its row of the Function. The summaries are made of all of those.
//!
//! Many sensors are in both places. A temperature is taken from IOHID, where it has a name, and a voltage or a current from
//! the SMC, where its format is known. What the module of the graphics has is left out.

use std::{
    collections::{BTreeMap, HashSet},
    io,
    sync::Arc,
    time::Instant,
};

use indexmap::IndexMap;
use nd_functions::{Access, Definition, HostFunctions, Origin, Reply, local, status};
use nd_sys::macos::{
    cf::Value as Property,
    hid,
    smc::{Key, Smc},
};
use nd_text::{fields::finalize_with_expiry, sanitize::fix_chart_name};

use super::{gpu, macos_module};
use crate::{
    ChartDef, Charts, Cx, Devices, Env, Every, Failure, Instance, Module, ModuleDef, Setup, Start,
    Table, Tick, Value, dim,
    hw_sensors::{self, HISTOGRAM, Histogram, Row},
};

mod kind;
mod system;

pub(super) use kind::{GRAPHICS_SENSOR, Kind, is_graphics_temperature};

pub(super) const MODULE: ModuleDef = ModuleDef {
    // a pass over IOHID waits for 50 to 120 ms, and the interfaces without documentation can hang
    thread: "P[macos sensors]",
    on_end: Some(|shared| shared.sensors.rows.clear()),
    ..macos_module(
        "sensors",
        "sensors",
        "sensors",
        Start::Module(system::start),
    )
};

/// Seconds between two readings of the currents and voltages of IOHID, when only the Function shows them.
const SELDOM: u32 = 10;

/// Reads without a value, in a row.
#[derive(Default)]
pub(super) struct Misses(u32);

impl Misses {
    const MOST: u32 = 3;

    /// Counts one more, and says whether the last value is not to be used any longer.
    pub fn are_too_many(&mut self) -> bool {
        self.0 = self.0.saturating_add(1);
        self.0 >= Self::MOST
    }
}

/// A value for a dimension with the divisor 1000.
pub(super) fn thousandths(value: f64) -> Value {
    Value::scaled((value * 1000.0).round(), 1.0)
}

/// For charts that are updated less often than the module runs.
pub(super) fn at_intervals<'a>(cx: &Cx<'a>, seconds: u32) -> Cx<'a> {
    Cx {
        tick: Tick {
            update_every: cx.tick.update_every.max(seconds),
            ..cx.tick
        },
        ..*cx
    }
}

/// A sensor of IOHID.
#[derive(Clone, Debug, Default)]
struct Service {
    product: Option<String>,
    location: Option<Property>,
    registry_id: Option<u64>,
    value: Option<f64>,
}

/// Where the sensors come from.
trait Source {
    fn smc(&mut self, look_for_keys: bool) -> io::Result<Vec<(Key, Option<f64>)>>;
    fn iohid(&mut self, kind: hid::Kind) -> io::Result<Vec<Service>>;
}

/// The part of the sensors that is read at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Group {
    Smc,
    Iohid(Kind),
}

impl Group {
    fn source(self) -> &'static str {
        match self {
            Self::Smc => "smc",
            Self::Iohid(_) => "iohid",
        }
    }
    fn driver(self) -> &'static str {
        match self {
            Self::Smc => "AppleSMC",
            Self::Iohid(_) => "IOHID",
        }
    }
    fn chip(self) -> &'static str {
        match self {
            Self::Smc => "AppleSMC",
            Self::Iohid(_) => "IOHIDEventSystemClient",
        }
    }
}

/// A sensor with a value, now.
#[derive(Debug)]
struct Seen {
    kind: Kind,
    /// What tells it from the others of its group.
    name: String,
    label: String,
    subsystem: &'static str,
    value: f64,
    /// Its key in the SMC, also when it was found elsewhere.
    key: Option<Key>,
    is_of_graphics: bool,
    /// Whether it is part of the summaries.
    counts: bool,
}

impl Seen {
    fn of_key(key: Key, value: f64) -> Option<Self> {
        let kind = Kind::of_key(key).filter(|kind| kind.accepts_from(key, value))?;
        Some(Self {
            kind,
            name: key.to_string(),
            label: kind::label_of_key(kind, key),
            subsystem: kind::subsystem_of_key(kind, key),
            value,
            key: Some(key),
            is_of_graphics: match kind {
                Kind::Temperature => is_graphics_temperature(key),
                Kind::Power => kind::is_graphics_power(key),
                _ => false,
            },
            counts: !kind::is_total(key),
        })
    }

    fn of_service(kind: Kind, service: &Service, name: Option<String>) -> Option<Self> {
        let value = service.value.filter(|value| kind.accepts(*value))?;
        let product = service.product.as_deref().filter(|name| !name.is_empty());
        let (subsystem, unnamed) = match kind {
            Kind::Temperature => ("thermal", "IOHID Temperature Sensor"),
            Kind::Current => ("pmu", "IOHID Current Sensor"),
            _ => ("pmu", "IOHID Voltage Sensor"),
        };
        let is_temperature = kind == Kind::Temperature;
        if is_temperature && product.is_some_and(|name| kind::is_open_input(name, value)) {
            return None;
        }
        let location = service.location.as_ref().and_then(Property::integer);
        let location = location.and_then(|number| u32::try_from(number).ok());
        Some(Self {
            kind,
            name: name?,
            label: product.unwrap_or(unnamed).to_owned(),
            subsystem: match product {
                Some(product) if is_temperature => kind::subsystem_of_product(product),
                _ => subsystem,
            },
            value,
            key: location.map(|number| Key(number.to_be_bytes())),
            is_of_graphics: product.is_some_and(|name| name.starts_with(GRAPHICS_SENSOR)),
            counts: !product.is_some_and(kind::is_calibration),
        })
    }
}

fn for_id(text: &str) -> String {
    String::from_utf8_lossy(&fix_chart_name(text)).into_owned()
}

/// The names of the sensors of IOHID in the ids of charts: the product alone when no other has it, or else with its
/// location, which a boot does not change. `None` for one that has neither.
fn names(kind: Kind, services: &[Service]) -> Vec<Option<String>> {
    let product = |service: &Service| for_id(service.product.as_deref().unwrap_or_default());
    let products: Vec<String> = services.iter().map(product).collect();
    let mut times: BTreeMap<&str, u32> = BTreeMap::new();
    for product in &products {
        *times.entry(product).or_default() += 1;
    }
    let name = |(service, product): (&Service, &String)| {
        if !product.is_empty() && times.get(&**product) == Some(&1) {
            return Some(product.clone());
        }
        let location = service.location.as_ref().and_then(|at| {
            let number = at.unsigned().map(|number| format!("{number:x}"));
            number.or_else(|| at.text().map(for_id))
        });
        let place = location
            .filter(|at| !at.is_empty())
            .map(|at| format!("location_{at}"))
            .or_else(|| Some(format!("registry_{:x}", service.registry_id?)))?;
        let first = if product.is_empty() {
            kind.name()
        } else {
            product
        };
        Some(format!("{first}_{place}"))
    };
    services.iter().zip(&products).map(name).collect()
}

/// A sensor that gave a value once.
struct Known {
    group: Group,
    kind: Kind,
    subsystem: &'static str,
    key: Option<Key>,
    counts: bool,
    /// The last one, until it is missing for too long.
    value: Option<f64>,
    misses: Misses,
    was_seen: bool,
    charts: Charts<f64>,
    row: Row,
}

/// The temperatures of a part of the machine.
struct Temperatures {
    min: f64,
    max: f64,
    sum: f64,
    count: u32,
}

impl Temperatures {
    const NONE: Self = Self {
        min: f64::INFINITY,
        max: f64::NEG_INFINITY,
        sum: 0.0,
        count: 0,
    };
    fn add(&mut self, celsius: f64) {
        self.min = self.min.min(celsius);
        self.max = self.max.max(celsius);
        self.sum += celsius;
        self.count += 1;
    }
}

static TEMPERATURE_SUMMARY: [ChartDef<Temperatures>; 1] = [ChartDef {
    type_id: "sensors",
    id: "temperature_subsystem_{}",
    context: "system.hw.sensor.temperature.subsystem",
    family: "Temperature",
    title: "Temperature Summary",
    units: "degrees Celsius",
    priority: 69992,
    dims: &[
        dim("min").scale(1, 1000).absolute(|t| thousandths(t.min)),
        dim("avg")
            .scale(1, 1000)
            .absolute(|t| thousandths(t.sum / f64::from(t.count))),
        dim("max").scale(1, 1000).absolute(|t| thousandths(t.max)),
    ],
    ..ChartDef::LINE
}];

static POWER_SUMMARY: [ChartDef<f64>; 1] = [ChartDef {
    type_id: "sensors",
    id: "power_subsystem_{}",
    context: "system.hw.sensor.power.subsystem",
    family: "Power",
    title: "Power Summary",
    units: "W",
    priority: 69994,
    dims: &[dim("power")
        .scale(1, 1000)
        .absolute(|watts| thousandths(*watts))],
    ..ChartDef::LINE
}];

/// The summaries of each part of the machine that has sensors now.
struct Summaries {
    histogram: Charts<Histogram>,
    temperature_table: Table<Temperatures>,
    temperatures: Devices<&'static str, Charts<Temperatures>>,
    power_table: Table<f64>,
    powers: Devices<&'static str, Charts<f64>>,
}

impl Summaries {
    fn new(env: &Env) -> Self {
        Self {
            histogram: env.table(&HISTOGRAM).charts(Instance::default()),
            temperature_table: env.table(&TEMPERATURE_SUMMARY),
            temperatures: Devices::default(),
            power_table: env.table(&POWER_SUMMARY),
            powers: Devices::default(),
        }
    }

    fn update<'a>(&mut self, cx: &Cx<'_>, sensors: impl Iterator<Item = &'a Known>) {
        let mut histogram = Histogram::default();
        let mut temperatures = BTreeMap::new();
        let mut powers = BTreeMap::new();
        for sensor in sensors.filter(|sensor| sensor.counts) {
            let Some(value) = sensor.value else { continue };
            match sensor.kind {
                Kind::Temperature => {
                    histogram.add(value);
                    let of_part = temperatures.entry(sensor.subsystem);
                    of_part.or_insert(Temperatures::NONE).add(value);
                }
                Kind::Power => *powers.entry(sensor.subsystem).or_insert(0.0) += value,
                _ => {}
            }
        }
        self.histogram.update(cx, &histogram);
        show(
            cx,
            &self.temperature_table,
            &mut self.temperatures,
            &temperatures,
        );
        show(cx, &self.power_table, &mut self.powers, &powers);
    }
}

fn show<S>(
    cx: &Cx<'_>,
    table: &Table<S>,
    charts: &mut Devices<&'static str, Charts<S>>,
    now: &BTreeMap<&'static str, S>,
) {
    let scanned = charts.scan(|charts| {
        for (subsystem, summary) in now {
            let instance = || Instance::new(*subsystem).label("subsystem", *subsystem);
            let charts = charts.visit(subsystem, || table.charts(instance()));
            charts.update(cx, summary);
        }
        Ok::<_, std::convert::Infallible>(())
    });
    let Ok(()) = scanned;
}

/// What the user wants.
struct Wishes {
    smc: bool,
    iohid: bool,
    smc_every: u32,
    look_every: u32,
}

impl Wishes {
    fn read(env: &Env) -> Self {
        let options = env.options();
        Self {
            smc: options.boolean("SMC sensors", true),
            iohid: options.boolean("IOHID sensors", true),
            look_every: options.interval("discovery every", 300, 10),
            smc_every: options.interval("SMC sample every", 10, 1),
        }
    }
}

struct Sensors<S> {
    env: Env,
    source: S,
    wishes: Wishes,
    smc: Every,
    look_for_keys: Every,
    /// Of the currents and voltages of IOHID.
    seldom: Every,
    tables: [(Kind, Table<f64>); 5],
    /// By the ids of their charts.
    known: IndexMap<String, Known>,
    summaries: Summaries,
}

impl<S: Source> Sensors<S> {
    fn new(env: &Env, source: S, wishes: Wishes) -> Self {
        if !gpu::MODULE.is_on(&*env.setup.options) {
            env.shared().graphics.leave_all();
        }
        Self {
            env: env.clone(),
            source,
            smc: Every::new(wishes.smc_every),
            look_for_keys: Every::new(wishes.look_every),
            seldom: Every::new(SELDOM),
            wishes,
            tables: Kind::ALL.map(|kind| (kind, env.table(kind.charts()))),
            known: IndexMap::new(),
            summaries: Summaries::new(env),
        }
    }

    fn table(&self, kind: Kind) -> Option<&Table<f64>> {
        let found = self.tables.iter().find(|(of, _)| *of == kind);
        found.map(|(_, table)| table)
    }

    fn has_charts(&self, kind: Kind) -> bool {
        self.table(kind).is_some_and(|table| !table.is_all_off())
    }

    /// The first pass over IOHID comes before that over the SMC, and its currents after it, so that what is in both is
    /// never shown twice.
    fn read(&mut self, cx: &Cx<'_>) -> io::Result<()> {
        let mut result = Ok(());
        if self.wishes.iohid {
            result = result.and(self.read_iohid(cx, hid::Kind::Temperature));
        }
        if self.wishes.smc && self.smc.due(&cx.tick) {
            result = result.and(self.read_smc(&at_intervals(cx, self.wishes.smc_every)));
        }
        if self.wishes.iohid {
            let is_due = self.seldom.due(&cx.tick);
            for (kind, of_iohid) in [
                (Kind::Current, hid::Kind::Current),
                (Kind::Voltage, hid::Kind::Voltage),
            ] {
                if is_due || self.has_charts(kind) {
                    result = result.and(self.read_iohid(cx, of_iohid));
                }
            }
        }
        result
    }

    fn read_smc(&mut self, cx: &Cx<'_>) -> io::Result<()> {
        let look_for_keys = self.look_for_keys.due(&cx.tick);
        let (values, result) = match self.source.smc(look_for_keys) {
            Ok(values) => (values, Ok(())),
            Err(error) => (Vec::new(), Err(error)),
        };
        let seen = values.into_iter();
        let seen = seen.filter_map(|(key, value)| Seen::of_key(key, value?));
        self.pass(cx, Group::Smc, seen.collect());
        result
    }

    fn read_iohid(&mut self, cx: &Cx<'_>, of_iohid: hid::Kind) -> io::Result<()> {
        let kind = match of_iohid {
            hid::Kind::Temperature => Kind::Temperature,
            hid::Kind::Current => Kind::Current,
            hid::Kind::Voltage => Kind::Voltage,
        };
        let (services, result) = match self.source.iohid(of_iohid) {
            Ok(services) => (services, Ok(())),
            Err(error) => (Vec::new(), Err(error)),
        };
        let seen = services.iter().zip(names(kind, &services));
        let seen = seen.filter_map(|(service, name)| Seen::of_service(kind, service, name));
        self.pass(cx, Group::Iohid(kind), seen.collect());
        result
    }

    /// The keys that the other source shows. See the head of this file for which one is preferred.
    fn keys_elsewhere(&self, group: Group) -> HashSet<(Kind, Key)> {
        let is_preferred = |known: &&Known| {
            let prefers = match known.group {
                Group::Smc => known.kind != Kind::Temperature,
                Group::Iohid(kind) => kind == Kind::Temperature,
            };
            prefers && known.group != group && known.value.is_some()
        };
        let preferred = self.known.values().filter(is_preferred);
        let keys = preferred.filter_map(|known| Some((known.kind, known.key?)));
        keys.collect()
    }

    /// Takes over what a group has now. Who is not in it any more, ends after some passes.
    fn pass(&mut self, cx: &Cx<'_>, group: Group, seen: Vec<Seen>) {
        let elsewhere = self.keys_elsewhere(group);
        let graphics = &self.env.shared().graphics;
        let (has_temperature, has_power) = (graphics.has_temperature(), graphics.has_power());
        for sensor in seen {
            let kind = sensor.kind;
            let of_graphics = match kind {
                Kind::Power => has_power,
                _ => has_temperature,
            };
            let id = format!("macos_{}_{}_{}", group.source(), kind.name(), sensor.name);
            let id = for_id(&id);
            if (sensor.is_of_graphics && of_graphics)
                || sensor
                    .key
                    .is_some_and(|key| elsewhere.contains(&(kind, key)))
            {
                self.forget(&id);
                continue;
            }
            // many voltages are of parts that this model does not have
            let is_nothing = kind == Kind::Voltage && thousandths(sensor.value) == Value::Is(0);
            if !self.known.contains_key(&id) {
                if is_nothing {
                    continue;
                }
                let Some(known) = self.begin(group, &id, &sensor) else {
                    continue;
                };
                self.known.insert(id.clone(), known);
            }
            if let Some(known) = self.known.get_mut(&id) {
                known.value = Some(sensor.value);
                known.misses = Misses::default();
                known.was_seen = true;
                known.charts.update(cx, &sensor.value);
                known.publish(&self.env, &id);
            }
        }
        for (id, known) in self
            .known
            .iter_mut()
            .filter(|(_, known)| known.group == group)
        {
            let was_seen = std::mem::take(&mut known.was_seen);
            if !was_seen && known.value.is_some() && known.misses.are_too_many() {
                known.value = None;
                known.charts.obsolete();
                known.publish(&self.env, id);
            }
        }
    }

    fn begin(&self, group: Group, id: &str, sensor: &Seen) -> Option<Known> {
        let kind = sensor.kind;
        let table = self.table(kind)?;
        let (source, chip) = (group.source(), group.chip());
        let path = match group {
            Group::Smc => format!("AppleSMC/{}", sensor.name),
            Group::Iohid(_) => format!("IOHID/{}/{}", kind.name(), sensor.name),
        };
        let instance = Instance::new(id)
            .title(&*sensor.label)
            .label("driver", group.driver())
            .label("subsystem", sensor.subsystem)
            .label("chip_id", chip)
            .label("device", chip)
            .label("feature", &*sensor.name)
            .label("label", &*sensor.label)
            .label("path", path)
            .label("source", source)
            .label("sensor", &*sensor.name);
        Some(Known {
            group,
            kind,
            subsystem: sensor.subsystem,
            key: sensor.key,
            counts: sensor.counts,
            value: None,
            misses: Misses::default(),
            was_seen: false,
            charts: table.charts(instance),
            row: Row {
                chart: format!("sensors.{id}"),
                label: sensor.label.clone(),
                kind: kind.name(),
                subsystem: sensor.subsystem.into(),
                source,
                chip: chip.into(),
                sensor: sensor.name.clone(),
                reading: f64::NAN,
                units: kind.units(),
                state: "missing",
                is_charted: !table.is_all_off(),
            },
        })
    }

    /// It is shown elsewhere.
    fn forget(&mut self, id: &str) {
        if let Some(mut known) = self.known.shift_remove(id) {
            known.charts.obsolete();
            self.env.shared().sensors.rows.remove(id);
        }
    }
}

impl Known {
    fn publish(&self, env: &Env, id: &str) {
        let row = Row {
            reading: self.value.unwrap_or(f64::NAN),
            state: if self.value.is_some() {
                "ok"
            } else {
                "missing"
            },
            ..self.row.clone()
        };
        env.shared().sensors.rows.put(id, row);
    }
}

impl<S: Source> Module for Sensors<S> {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let result = self.read(cx);
        self.summaries.update(cx, self.known.values());
        self.env.shared().sensors.passed(cx.tick.update_every);
        Ok(result?)
    }
}

const HELP: &str = "Lists all hardware sensors discovered on this host (SMC and IOHID), with their current readings - including \
                    the sensors that are aggregated into the summary charts and not charted individually.";

/// The answer of the Function.
pub fn table(setup: &Setup, hostname: &str, now: i64) -> Vec<u8> {
    finalize_with_expiry(setup.shared.sensors.table(hostname, HELP), now + 1)
}

/// Whether the user left the module on, with a source to look at.
fn is_wanted(setup: &Arc<Setup>) -> bool {
    // the options of a module that is off stay out of the page of the configuration
    if !MODULE.is_on(&*setup.options) {
        return false;
    }
    let options = setup.env(&MODULE).options();
    options.boolean("enabled", true)
        && (options.boolean("SMC sensors", true) || options.boolean("IOHID sensors", true))
}

/// Offers the Function, on a machine that has sensors.
pub(super) fn register(setup: &Arc<Setup>, host: &HostFunctions, hostname: &str) {
    if !is_wanted(setup) || !Smc::exists() {
        return;
    }
    let (setup, hostname) = (setup.clone(), hostname.to_owned());
    let provider = local(move |_| {
        if setup.shared.sensors.are_old(Instant::now()) {
            return Reply::error(status::SERVICE_UNAVAILABLE, hw_sensors::TOO_OLD);
        }
        Reply::json(status::OK, table(&setup, &hostname, nd_base::now_s()))
    });
    let definition = Definition {
        name: hw_sensors::FUNCTION.as_bytes(),
        help: HELP.as_bytes(),
        tags: b"top",
        timeout_s: 10,
        access: Access::ANY,
        ..Definition::default()
    };
    host.register(Origin::Daemon, definition, provider);
}

#[cfg(test)]
mod tests;
