// SPDX-License-Identifier: GPL-3.0-or-later
use std::{cell::RefCell, rc::Rc};

use super::*;
use crate::modules::windows::{Rig, tests};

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
    let rig = tests::rig("GetSensors", options, |env| {
        Ok(Box::new(Sensors::new(env, source)))
    });
    (rig, machine)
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
