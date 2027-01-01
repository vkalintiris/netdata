// SPDX-License-Identifier: GPL-3.0-or-later
//! The sensors of the Sensor API of Windows: the state of each, what it measures, and how many temperatures are in each
//! band.
//!
//! A sensor does not say what it is. The first field of [`KINDS`] that its report has decides; one that has none of them
//! shows its custom values. Numbers are kept in hundredths.

use std::collections::{HashMap, HashSet};

use super::{Collector, Env, ModuleDef, windows_module};
use crate::{
    ChartDef, Charts, Cx, Device, Devices, DynChart, DynTable, Failure, Instance, Module, Section,
    Table, Value, dim, dyn_dim,
};

/// The GUID of a group of properties, and the number of one in it.
pub(super) type Key = (u128, u32);

const PROPERTY: u128 = 0x7F83_83EC_D3EC_495C_A8CF_B8BB_E85C_2920;
const ENVIRONMENTAL: u128 = 0x8B0A_A2F1_2D57_42EE_8CC0_4D27_622B_46C4;
const ELECTRICAL: u128 = 0xBBB2_46D1_E242_4780_A2D3_CDED_84F3_5842;
const LIGHT: u128 = 0xE4C7_7CE2_DCB7_46E9_8439_4FEC_5488_33A6;
const LOCATION: u128 = 0x055C_74D8_CA6F_47D6_95C6_1ED3_637A_0FF4;
const MECHANICAL: u128 = 0x3856_4A7C_F2F2_49BB_9B2B_BA60_F66A_58DF;
const BIOMETRIC: u128 = 0x2299_288A_6D9E_4B0B_B7EC_3528_F89E_40AF;
const ORIENTATION: u128 = 0x1637_D8A2_4248_4275_865D_558D_E84A_EDFD;
const MOTION: u128 = 0x3F8A_69A2_07C5_4E48_A965_CD79_7AAB_56D5;
const CUSTOM: u128 = 0xB14C_764F_07CF_41E8_9D82_EBE3_D077_6A6F;

const MANUFACTURER: Key = (PROPERTY, 6);
const MODEL: Key = (PROPERTY, 7);
const FRIENDLY_NAME: Key = (PROPERTY, 9);
/// `CUSTOM_VALUE1` to `CUSTOM_VALUE24`.
const CUSTOM_VALUES: std::ops::Range<u32> = 7..31;

/// What a field of a report has.
#[derive(Clone, Copy, Debug)]
pub(super) enum Raw {
    Unsigned(u32),
    Float(f64),
    Bool(bool),
}

impl Raw {
    fn hundredths(self) -> Value {
        match self {
            Self::Unsigned(value) => (i64::from(value) * 100).into(),
            Self::Float(value) => Value::scaled(value, 100.0),
            Self::Bool(value) => (i64::from(value) * 100).into(),
        }
    }
}

pub(super) trait Report {
    /// None when the report does not have the field.
    fn value(&self, key: Key) -> Option<Raw>;
}

pub(super) trait Sensor {
    type Report: Report;
    fn id(&self) -> Option<u128>;
    /// `SensorState`: 0 is ready.
    fn state(&self) -> u32;
    fn text(&self, key: Key) -> Option<String>;
    fn report(&self) -> Option<Self::Report>;
}

/// Where the sensors come from.
pub(super) trait Source {
    type Sensor<'a>: Sensor
    where
        Self: 'a;
    fn sensors(&mut self) -> Result<Vec<Self::Sensor<'_>>, Failure>;
}

/// What a sensor can measure, and its chart. The title of the chart is filled in, as the user may give another.
struct Kind {
    /// One, three for the axes of a vector, or none for the custom values.
    fields: &'static [Key],
    title: &'static str,
    chart: ChartDef<()>,
}

const fn kind(
    fields: &'static [Key],
    context: &'static str,
    title: &'static str,
    units: &'static str,
    family: &'static str,
    priority: i32,
) -> Kind {
    Kind {
        fields,
        title,
        chart: ChartDef {
            type_id: "sensors",
            id: "sensors.{}_input",
            context,
            family,
            title: "{}",
            units,
            priority,
            ..ChartDef::LINE
        },
    }
}

const TEMPERATURE: usize = 0;
const COLOR: usize = 5;
const CUSTOM_KIND: usize = 19;

/// In the order in which C tries them.
static KINDS: [Kind; 20] = [
    kind(
        &[(ENVIRONMENTAL, 2)],
        "system.hw.sensor.temperature.input",
        "Sensor Temperature",
        "Cel",
        "Temperature",
        70000,
    ),
    kind(
        &[(ELECTRICAL, 7)],
        "system.hw.sensor.power.input",
        "Sensor Power",
        "W",
        "Power",
        70006,
    ),
    kind(
        &[(ELECTRICAL, 3)],
        "system.hw.sensor.current.input",
        "Sensor Current",
        "A",
        "Current",
        70003,
    ),
    kind(
        &[(ENVIRONMENTAL, 3)],
        "system.hw.sensor.humidity.input",
        "Sensor Humidity",
        "%",
        "Humidity",
        70004,
    ),
    kind(
        &[(LIGHT, 2)],
        "system.hw.sensor.lux.input",
        "Ambient light level",
        "lx",
        "illuminance",
        70010,
    ),
    kind(
        &[(LIGHT, 3)],
        "system.hw.sensor.color.input",
        "Color temperature of light",
        "Cel",
        "Temperature",
        70011,
    ),
    kind(
        &[(ELECTRICAL, 2)],
        "system.hw.sensor.voltage.input",
        "Electrical potential",
        "V",
        "Potential",
        70012,
    ),
    kind(
        &[(ELECTRICAL, 5)],
        "system.hw.sensor.resistance.input",
        "Electrical resistence",
        "Ohms",
        "Resistance",
        70013,
    ),
    kind(
        &[(ELECTRICAL, 4)],
        "system.hw.sensor.capacitance.input",
        "Electrical capacitance",
        "F",
        "Capacitance",
        70023,
    ),
    kind(
        &[(ELECTRICAL, 6)],
        "system.hw.sensor.inductance.input",
        "Electrical inductance",
        "H",
        "Inductance",
        70024,
    ),
    kind(
        &[(ENVIRONMENTAL, 4)],
        "system.hw.sensor.pressure.input",
        "Ambient atmospheric pressure",
        "Pa",
        "Pressure",
        70014,
    ),
    kind(
        &[(LOCATION, 2)],
        "system.hw.sensor.latitude.input",
        "Geographic latitude",
        "Degrees",
        "Location",
        70015,
    ),
    kind(
        &[(LOCATION, 3)],
        "system.hw.sensor.longitude.input",
        "Geographic longitude",
        "Degrees",
        "Location",
        70016,
    ),
    kind(
        &[(MECHANICAL, 4)],
        "system.hw.sensor.force.input",
        "Force",
        "N",
        "Force",
        70017,
    ),
    kind(
        &[(MECHANICAL, 6)],
        "system.hw.sensor.gauge_pressure.input",
        "Gauge Pressure",
        "Pa",
        "Pressure",
        70018,
    ),
    kind(
        &[(BIOMETRIC, 2)],
        "system.hw.sensor.human_presence.input",
        "Human presence",
        "presence",
        "Presence",
        70020,
    ),
    kind(
        &[(BIOMETRIC, 3)],
        "system.hw.sensor.human_proximity.input",
        "Human proximity",
        "m",
        "Proximity",
        70021,
    ),
    kind(
        &[(ORIENTATION, 8), (ORIENTATION, 9), (ORIENTATION, 10)],
        "system.hw.sensor.distance.input",
        "Distance",
        "m",
        "Distance",
        70019,
    ),
    kind(
        &[(MOTION, 2), (MOTION, 3), (MOTION, 4)],
        "system.hw.sensor.acceleration.input",
        "Acceleration.",
        "g",
        "Acceleration",
        70022,
    ),
    // each such chart has a number of its own, in its context and its priority
    kind(
        &[],
        "system.hw.sensor.custom{}.input",
        "Custom Chart",
        "nd",
        "sensors",
        70100,
    ),
];

static STATES: [ChartDef<u32>; 1] = [ChartDef {
    type_id: "sensors",
    id: "{}_state",
    context: "system.hw.sensor.state",
    family: "sensors",
    title: "Current sensor state.",
    units: "status",
    priority: 69999,
    dims: &[
        dim("ready").absolute(|state: &u32| (*state == 0).into()),
        dim("not_available").absolute(|state: &u32| (*state == 1).into()),
        dim("no_data").absolute(|state: &u32| (*state == 2).into()),
        dim("initializing").absolute(|state: &u32| (*state == 3).into()),
        dim("access_denied").absolute(|state: &u32| (*state == 4).into()),
        dim("error").absolute(|state: &u32| (*state == 5).into()),
    ],
    ..ChartDef::LINE
}];

/// The bands of `common-contexts/hw-sensors.h`, which all systems share: each dimension counts the sensors below its name
/// and not below the name before it.
const BOUNDS: [f64; 9] = [40.0, 50.0, 60.0, 70.0, 80.0, 85.0, 90.0, 95.0, 100.0];
type Bands = [u32; BOUNDS.len() + 1];

static HISTOGRAM: [ChartDef<Bands>; 1] = [ChartDef {
    type_id: "sensors",
    id: "temperature_histogram",
    context: "system.hw.sensor.temperature.histogram",
    family: "Temperature",
    title: "Temperature Sensors Distribution",
    units: "sensors",
    priority: 69990,
    kind: nd_base::ChartType::Heatmap,
    // no chart on a machine without temperatures
    when: Some(|bands: &Bands| bands.iter().any(|count| *count > 0)),
    dims: &[
        dim("40").absolute(|b: &Bands| b[0].into()),
        dim("50").absolute(|b: &Bands| b[1].into()),
        dim("60").absolute(|b: &Bands| b[2].into()),
        dim("70").absolute(|b: &Bands| b[3].into()),
        dim("80").absolute(|b: &Bands| b[4].into()),
        dim("85").absolute(|b: &Bands| b[5].into()),
        dim("90").absolute(|b: &Bands| b[6].into()),
        dim("95").absolute(|b: &Bands| b[7].into()),
        dim("100").absolute(|b: &Bands| b[8].into()),
        dim("+Inf").absolute(|b: &Bands| b[9].into()),
    ],
    ..ChartDef::LINE
}];

fn band(celsius: f64) -> usize {
    BOUNDS.partition_point(|bound| celsius >= *bound)
}

/// The kind of a sensor and the fields that it shows. None while its report has nothing of use.
fn detect(report: &impl Report) -> Option<(usize, Vec<Key>)> {
    let has = |key: &Key| report.value(*key).is_some();
    let known = KINDS
        .iter()
        .enumerate()
        .find(|(_, kind)| kind.fields.first().is_some_and(has));
    if let Some((at, kind)) = known {
        return Some((at, kind.fields.to_vec()));
    }
    let custom: Vec<Key> = CUSTOM_VALUES.map(|pid| (CUSTOM, pid)).filter(has).collect();
    (!custom.is_empty()).then_some((CUSTOM_KIND, custom))
}

/// What the user says in `[plugin:windows:GetSensors:NAME]`; without units nothing of it counts.
struct Override {
    units: String,
    title: Option<String>,
    multiplier: i32,
}

impl Override {
    fn read(options: &Section, name: &str) -> Option<Self> {
        let section = options.device(name).only_if_set();
        let units = section.text("units", "");
        (!units.is_empty()).then(|| {
            let title = section.text("title", "");
            let multiplier = section.number("multiplier", 1);
            Self {
                units,
                title: (!title.is_empty()).then_some(title),
                multiplier: i32::try_from(multiplier).unwrap_or(1),
            }
        })
    }
}

/// The chart of what a sensor measures.
struct Data {
    kind: usize,
    fields: Vec<Key>,
    names: Vec<String>,
    multiplier: i32,
    chart: DynChart,
}

impl Data {
    /// The hundredths of each field; a color temperature comes in Kelvin.
    fn values(&self, report: Option<&impl Report>) -> Vec<Value> {
        let value = |key: &Key| {
            let raw = report.and_then(|report| report.value(*key));
            let value = raw.map_or(Value::Gap, Raw::hundredths);
            match value {
                Value::Is(kelvin) if self.kind == COLOR => Value::Is(kelvin - 27_315),
                value => value,
            }
        };
        self.fields.iter().map(value).collect()
    }
}

/// What is kept of one sensor.
struct Known {
    /// The friendly name, made one of its own when another sensor has it.
    name: String,
    instance: Instance,
    states: Charts<u32>,
    user: Option<Override>,
    data: Option<Data>,
}

impl Device for Known {
    fn gone(&mut self) {
        self.states.obsolete();
        if let Some(data) = &mut self.data {
            data.chart.obsolete();
        }
    }
}

/// What makes the charts of sensors.
struct Charting {
    env: Env,
    options: Section,
    states: Table<u32>,
    /// By kind and the units of the user.
    tables: HashMap<(usize, Option<String>), DynTable>,
    /// How many custom charts there were: their numbers are not used again.
    customs: i32,
}

impl Charting {
    fn table(&mut self, at: usize, units: Option<&str>) -> Option<DynTable> {
        let kind = KINDS.get(at)?;
        let env = &self.env;
        let table = self
            .tables
            .entry((at, units.map(str::to_owned)))
            .or_insert_with(|| match units {
                None => env.dynamic(&kind.chart),
                // A table lives as long as the program. There are no more of these than sections that the user wrote
                Some(units) => env.dynamic(Box::leak(Box::new(ChartDef {
                    units: String::from(units).leak(),
                    ..kind.chart
                }))),
            });
        Some(table.clone())
    }

    /// A sensor that is seen for the first time. None for one without a name, which has no charts.
    fn sensor(&self, sensor: &impl Sensor, taken: &mut HashSet<String>) -> Option<Known> {
        let friendly = sensor.text(FRIENDLY_NAME)?;
        let mut name = friendly.clone();
        let mut number = 1;
        while !taken.insert(name.clone()) {
            number += 1;
            name = format!("{friendly}_{number}");
        }
        let text = |key| sensor.text(key).unwrap_or_default();
        let instance = Instance::new(name.as_str())
            .sanitized()
            .label("label", friendly.as_str())
            .label("manufacturer", text(MANUFACTURER))
            .label("model", text(MODEL));
        Some(Known {
            states: self.states.charts(instance.clone()),
            user: Override::read(&self.options, &friendly),
            data: None,
            name,
            instance,
        })
    }

    fn data(&mut self, known: &Known, report: &impl Report) -> Option<Data> {
        let (at, fields) = detect(report)?;
        let user = known.user.as_ref();
        let table = self.table(at, user.map(|user| user.units.as_str()))?;
        let title = user.and_then(|user| user.title.as_deref());
        let mut instance = known
            .instance
            .clone()
            .title(title.unwrap_or(KINDS.get(at)?.title));
        if at == CUSTOM_KIND {
            self.customs += 1;
            instance = instance
                .context(self.customs.to_string())
                .priority(self.customs - 1);
        }
        let names = match (at, fields.len()) {
            (CUSTOM_KIND, count) => (0..count).map(|i| format!("input{i}")).collect(),
            (_, 1) => vec!["input".into()],
            _ => ["inputX", "inputY", "inputZ"].map(String::from).into(),
        };
        Some(Data {
            kind: at,
            fields,
            names,
            multiplier: user.map_or(1, |user| user.multiplier),
            chart: table.chart(instance),
        })
    }

    fn update(&mut self, cx: &Cx<'_>, known: &mut Known, sensor: &impl Sensor, bands: &mut Bands) {
        known.states.update(cx, &sensor.state());
        let report = sensor.report();
        if known.data.is_none()
            && let Some(report) = &report
        {
            known.data = self.data(known, report);
        }
        let Some(data) = &mut known.data else { return };
        let values = data.values(report.as_ref());
        if data.kind == TEMPERATURE
            && let Some(Value::Is(hundredths)) = values.first()
        {
            let celsius = *hundredths as f64 * f64::from(data.multiplier) / 100.0;
            if let Some(count) = bands.get_mut(band(celsius)) {
                *count += 1;
            }
        }
        let multiplier = data.multiplier;
        let dims = data
            .names
            .iter()
            .zip(values)
            .map(|(name, value)| dyn_dim(name).scale(multiplier, 100).absolute(value));
        data.chart.update(cx, dims);
    }
}

/// The entry of the module, with `C` to start it: the sensors come from Windows.
pub(super) const fn entry<C: Collector>() -> ModuleDef {
    ModuleDef {
        // a driver may keep a call waiting
        thread: "P[sensors]",
        ..windows_module::<C>("GetSensors")
    }
}

pub(super) struct Sensors<S> {
    source: S,
    charting: Charting,
    histogram: Charts<Bands>,
    /// By identifier. None is a sensor without a name.
    known: Devices<u128, Option<Known>>,
}

impl<S: Source> Sensors<S> {
    pub(super) fn new(env: &Env, source: S) -> Self {
        Self {
            source,
            charting: Charting {
                env: env.clone(),
                options: env.options(),
                states: env.table(&STATES),
                tables: HashMap::new(),
                customs: 0,
            },
            histogram: env.table(&HISTOGRAM).charts(Instance::default()),
            known: Devices::default(),
        }
    }
}

impl<S: Source> Module for Sensors<S> {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let Self {
            source,
            charting,
            histogram,
            known,
        } = self;
        let mut sensors: Vec<_> = source
            .sensors()?
            .into_iter()
            .filter_map(|sensor| Some((sensor.id()?, sensor)))
            .collect();
        // the custom charts are numbered in this order
        sensors.sort_by_key(|(id, _)| *id);
        let mut taken: HashSet<String> = known
            .iter()
            .filter_map(|(_, known)| Some(known.as_ref()?.name.clone()))
            .collect();
        let mut bands = Bands::default();
        known.scan(|known| {
            for (id, sensor) in &sensors {
                let slot = known.visit(id, || charting.sensor(sensor, &mut taken));
                if let Some(known) = slot {
                    charting.update(cx, known, sensor, &mut bands);
                }
            }
            Ok::<_, Failure>(())
        })?;
        histogram.update(cx, &bands);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, path::Path, rc::Rc};

    use super::*;
    use crate::modules::windows::Rig;

    struct NoMachine;

    impl Collector for NoMachine {
        fn start(_: &Env) -> Result<Box<dyn Module>, Failure> {
            Err(Failure::disable("only in a test"))
        }
    }

    #[derive(Clone, Default)]
    struct Made {
        id: u128,
        name: Option<&'static str>,
        state: u32,
        /// None is a sensor that gives no report.
        fields: Option<Vec<(Key, Raw)>>,
    }

    fn made(id: u128, name: &'static str, fields: &[(Key, Raw)]) -> Made {
        Made {
            id,
            name: Some(name),
            state: 0,
            fields: Some(fields.into()),
        }
    }

    impl Report for Vec<(Key, Raw)> {
        fn value(&self, key: Key) -> Option<Raw> {
            let found = self.iter().find(|(there, _)| *there == key);
            found.map(|(_, value)| *value)
        }
    }

    impl Sensor for Made {
        type Report = Vec<(Key, Raw)>;
        fn id(&self) -> Option<u128> {
            Some(self.id)
        }
        fn state(&self) -> u32 {
            self.state
        }
        fn text(&self, key: Key) -> Option<String> {
            let text = match key {
                FRIENDLY_NAME => self.name?,
                MODEL => "M",
                _ => return None,
            };
            Some(text.into())
        }
        fn report(&self) -> Option<Self::Report> {
            self.fields.clone()
        }
    }

    /// None is a list that cannot be read.
    type Machine = Rc<RefCell<Option<Vec<Made>>>>;

    struct Listed(Machine);

    impl Source for Listed {
        type Sensor<'a> = Made;
        fn sensors(&mut self) -> Result<Vec<Made>, Failure> {
            let list = self.0.borrow().clone();
            list.ok_or_else(|| Failure::Skip("no list".into()))
        }
    }

    fn rig(options: &[(&str, &str, &str)], sensors: &[Made]) -> (Rig, Machine) {
        let machine: Machine = Rc::new(RefCell::new(Some(sensors.into())));
        let source = Listed(machine.clone());
        let options = options.iter().copied();
        let rig = Rig::start_with(&entry::<NoMachine>(), Path::new(""), options, |env| {
            Ok(Box::new(Sensors::new(env, source)))
        });
        (rig.unwrap(), machine)
    }

    fn values(rig: &Rig, chart: &str) -> Vec<(String, Option<i64>)> {
        let chart = rig.recorder.chart(chart).unwrap();
        let dims = chart.dimensions.into_iter();
        dims.map(|d| (d.id, d.value)).collect()
    }

    fn named<const N: usize>(list: [(&str, i64); N]) -> Vec<(String, Option<i64>)> {
        list.map(|(id, value)| (id.into(), Some(value))).into()
    }

    const CELSIUS: Key = (ENVIRONMENTAL, 2);
    const HISTOGRAM_ID: &str = "sensors.temperature_histogram";

    #[test]
    fn a_temperature_has_a_state_a_value_and_a_band() {
        let (mut rig, machine) = rig(&[], &[made(1, "CPU t", &[(CELSIUS, Raw::Float(85.0))])]);
        rig.collect().unwrap();

        let chart = rig.recorder.chart("sensors.sensors.CPU_t_input").unwrap();
        assert_eq!(chart.context, "system.hw.sensor.temperature.input");
        assert_eq!(chart.module, "GetSensors");
        assert_eq!(
            (chart.title.as_str(), chart.units.as_str(), chart.priority),
            ("Sensor Temperature", "Cel", 70000)
        );
        assert_eq!(chart.family, "Temperature");
        let labels: Vec<_> = chart
            .labels
            .iter()
            .map(|label| (label.name.as_str(), label.value.as_str()))
            .collect();
        assert_eq!(
            labels,
            [
                ("label", "CPU t"),
                ("manufacturer", "[none]"),
                ("model", "M")
            ]
        );
        assert_eq!(chart.dimensions[0].divisor, 100);
        assert_eq!(
            values(&rig, "sensors.sensors.CPU_t_input"),
            named([("input", 8500)])
        );

        let state = rig.recorder.chart("sensors.CPU_t_state").unwrap();
        assert_eq!(state.context, "system.hw.sensor.state");
        assert_eq!(state.value("ready"), Some(1));
        assert_eq!(state.value("error"), Some(0));

        let bands = rig.recorder.chart(HISTOGRAM_ID).unwrap();
        assert_eq!(bands.context, "system.hw.sensor.temperature.histogram");
        assert_eq!(bands.value("90"), Some(1));
        assert_eq!(bands.value("85"), Some(0));

        // a sensor without a report keeps its state, and is a gap that no band counts
        machine.borrow_mut().as_mut().unwrap()[0] = Made {
            id: 1,
            name: Some("CPU t"),
            state: 2,
            fields: None,
        };
        rig.after(1).unwrap();
        let chart = rig.recorder.chart("sensors.sensors.CPU_t_input").unwrap();
        assert_eq!(chart.updates, 1);
        let state = rig.recorder.chart("sensors.CPU_t_state").unwrap();
        assert_eq!(state.value("no_data"), Some(1));
        let bands = rig.recorder.chart(HISTOGRAM_ID).unwrap();
        assert_eq!(bands.value("90"), Some(0));
    }

    #[test]
    fn the_fields_of_a_report_decide_the_chart() {
        let float = Raw::Float;
        let sensors = [
            made(1, "light", &[((LIGHT, 3), float(6500.0))]),
            made(2, "there", &[((BIOMETRIC, 2), Raw::Bool(true))]),
            made(
                3,
                "moves",
                &[((MOTION, 2), float(0.5)), ((MOTION, 4), float(-1.25))],
            ),
            made(
                4,
                "fan",
                &[
                    ((CUSTOM, 8), Raw::Unsigned(900)),
                    ((CUSTOM, 9), float(f64::NAN)),
                ],
            ),
            made(5, "other", &[((CUSTOM, 7), float(1.5))]),
        ];
        let (mut rig, _) = rig(&[], &sensors);
        rig.collect().unwrap();

        // Kelvin in the report, Celsius in the chart; it is no temperature of the machine
        assert_eq!(
            values(&rig, "sensors.sensors.light_input"),
            named([("input", 622_685)])
        );
        assert_eq!(
            values(&rig, "sensors.sensors.there_input"),
            named([("input", 100)])
        );
        assert!(rig.recorder.chart(HISTOGRAM_ID).is_none());
        let moves = values(&rig, "sensors.sensors.moves_input");
        assert_eq!(
            moves,
            [
                ("inputX".into(), Some(50)),
                ("inputY".into(), None),
                ("inputZ".into(), Some(-125))
            ]
        );
        let fan = rig.recorder.chart("sensors.sensors.fan_input").unwrap();
        assert_eq!(fan.context, "system.hw.sensor.custom1.input");
        assert_eq!((fan.priority, fan.family.as_str()), (70100, "sensors"));
        assert_eq!(
            values(&rig, "sensors.sensors.fan_input"),
            [("input0".into(), Some(90_000)), ("input1".into(), None)]
        );
        let other = rig.recorder.chart("sensors.sensors.other_input").unwrap();
        assert_eq!(other.context, "system.hw.sensor.custom2.input");
        assert_eq!(other.priority, 70101);
    }

    #[test]
    fn a_chart_waits_for_the_first_value() {
        let mut sensor = made(1, "late", &[]);
        sensor.state = 3;
        let (mut rig, machine) = rig(&[], &[sensor]);
        rig.collect().unwrap();
        assert_eq!(rig.recorder.live(), ["sensors.late_state"]);

        *machine.borrow_mut() = Some(vec![made(1, "late", &[((ELECTRICAL, 2), Raw::Float(3.3))])]);
        rig.after(1).unwrap();
        assert_eq!(
            values(&rig, "sensors.sensors.late_input"),
            named([("input", 330)])
        );
    }

    #[test]
    fn the_user_can_say_what_a_sensor_is() {
        let section = "plugin:windows:GetSensors:fan";
        let options = [
            (section, "units", "RPM"),
            (section, "title", "Speed"),
            (section, "multiplier", "100"),
            ("plugin:windows:GetSensors:hot", "title", "ignored"),
        ];
        let sensors = [
            made(1, "fan", &[((CUSTOM, 7), Raw::Float(12.0))]),
            made(2, "hot", &[(CELSIUS, Raw::Unsigned(30))]),
        ];
        let (mut rig, _) = rig(&options, &sensors);
        rig.collect().unwrap();

        let fan = rig.recorder.chart("sensors.sensors.fan_input").unwrap();
        assert_eq!((fan.units.as_str(), fan.title.as_str()), ("RPM", "Speed"));
        assert_eq!(fan.dimensions[0].multiplier, 100);
        let hot = rig.recorder.chart("sensors.sensors.hot_input").unwrap();
        assert_eq!(hot.title, "Sensor Temperature");
    }

    #[test]
    fn sensors_come_and_go() {
        let temperature = |id, name, value| made(id, name, &[(CELSIUS, Raw::Float(value))]);
        let nameless = Made {
            id: 9,
            ..Made::default()
        };
        let both = [
            temperature(2, "t", 101.0),
            temperature(1, "t", 10.0),
            nameless,
        ];
        let (mut rig, machine) = rig(&[], &both);
        rig.collect().unwrap();
        // two of one name are two; the first by identifier has the name as it is
        assert_eq!(
            values(&rig, "sensors.sensors.t_input"),
            named([("input", 1000)])
        );
        assert_eq!(
            values(&rig, "sensors.sensors.t_2_input"),
            named([("input", 10100)])
        );
        assert_eq!(rig.recorder.live().len(), 5);
        let bands = rig.recorder.chart(HISTOGRAM_ID).unwrap();
        assert_eq!((bands.value("40"), bands.value("+Inf")), (Some(1), Some(1)));

        *machine.borrow_mut() = None;
        assert!(rig.after(1).is_err());
        assert_eq!(rig.recorder.live().len(), 5);

        *machine.borrow_mut() = Some(vec![temperature(2, "t", 45.0)]);
        rig.after(1).unwrap();
        assert_eq!(
            rig.recorder.live(),
            [
                "sensors.sensors.t_2_input",
                "sensors.t_2_state",
                HISTOGRAM_ID
            ]
        );
    }

    #[test]
    fn the_bands_end_below_their_names() {
        for (celsius, expected) in [
            (-40.0, 0),
            (39.99, 0),
            (40.0, 1),
            (80.0, 5),
            (99.9, 8),
            (100.0, 9),
        ] {
            assert_eq!(band(celsius), expected, "{celsius}");
        }
    }
}
