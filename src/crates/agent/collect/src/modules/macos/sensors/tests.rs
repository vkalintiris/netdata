// SPDX-License-Identifier: GPL-3.0-or-later
use std::{cell::RefCell, path::Path, rc::Rc};

use super::*;
use crate::{Recorded, Rig};

const SECTION: &str = "plugin:macos:sensors";

#[derive(Default)]
struct Mac {
    smc: Vec<(&'static [u8; 4], f64)>,
    /// None is a source that is gone.
    temperatures: Option<Vec<Service>>,
    voltages: Vec<Service>,
}

struct Made(Rc<RefCell<Mac>>);

impl Source for Made {
    fn smc(&mut self, _: bool) -> io::Result<Vec<(Key, Option<f64>)>> {
        let mac = self.0.borrow();
        Ok(mac
            .smc
            .iter()
            .map(|(key, value)| (Key(**key), Some(*value)))
            .collect())
    }
    fn iohid(&mut self, kind: hid::Kind) -> io::Result<Vec<Service>> {
        let mac = self.0.borrow();
        match kind {
            hid::Kind::Temperature => mac.temperatures.clone(),
            hid::Kind::Voltage => Some(mac.voltages.clone()),
            hid::Kind::Current => Some(Vec::new()),
        }
        .ok_or_else(|| io::Error::other("gone"))
    }
}

fn service(product: &str, key: &[u8; 4], value: f64) -> Service {
    Service {
        product: Some(product.into()),
        location: Some(Property::Integer(u32::from_be_bytes(*key).into())),
        registry_id: Some(0x100),
        value: Some(value),
    }
}

fn rig(options: &[(&str, &str, &str)], mac: Mac) -> (Rig, Rc<RefCell<Mac>>) {
    let mac = Rc::new(RefCell::new(mac));
    let source = Made(mac.clone());
    let rig = Rig::start_with(&MODULE, Path::new(""), options.iter().copied(), |env| {
        Ok(Box::new(Sensors::new(env, source, Wishes::read(env))))
    });
    (rig.unwrap(), mac)
}

fn chart(rig: &Rig, id: &str) -> Recorded {
    rig.recorder.chart(id).unwrap_or_else(|| panic!("{id}"))
}

/// The label, the state and the reading of each row of the Function.
fn rows(rig: &Rig) -> Vec<(String, String, Option<f64>)> {
    let table: serde_json::Value = serde_json::from_slice(&table(&rig.setup, "box", 1)).unwrap();
    assert_eq!(table["columns"].as_object().unwrap().len(), 17);
    let rows = table["data"].as_array().unwrap().iter();
    let text = |value: &serde_json::Value| value.as_str().unwrap().to_owned();
    rows.map(|row| {
        assert_eq!(row.as_array().unwrap().len(), 17);
        (text(&row[0]), text(&row[9]), row[7].as_f64())
    })
    .collect()
}

#[test]
fn summaries_count_each_sensor_once() {
    let (mut rig, _) = rig(
        &[],
        Mac {
            smc: vec![
                (b"Tp01", 62.0),
                // also in IOHID
                (b"TP1b", 50.0),
                // no sensor at this place
                (b"Tz11", 0.0),
                // the module of the graphics has it
                (b"Tg05", 70.0),
                (b"TG9B", 30.0),
                (b"PZC0", 2.0),
                (b"PZC1", 1.5),
                (b"PHPB", 65.0),
                (b"PSTR", 24.0),
                (b"#KEY", 7.0),
            ],
            temperatures: Some(vec![
                service("PMU tdie1", b"TP1b", 51.0),
                service("PMU tdev1", b"TP1d", -1.5),
                service("PMU tcal", b"TPcl", 51.85),
                service("NAND CH0 temp", b"TN0n", 40.0),
            ]),
            ..Mac::default()
        },
    );
    rig.collect().unwrap();
    let mut live = rig.recorder.live();
    live.sort();
    assert_eq!(
        live,
        [
            "sensors.power_subsystem_power",
            "sensors.temperature_histogram",
            "sensors.temperature_subsystem_battery",
            "sensors.temperature_subsystem_cpu",
            "sensors.temperature_subsystem_soc",
            "sensors.temperature_subsystem_storage",
        ]
    );
    let soc = chart(&rig, "sensors.temperature_subsystem_soc");
    assert_eq!(
        (soc.value("min"), soc.value("max")),
        (Some(51_000), Some(51_000))
    );
    assert_eq!(soc.label("subsystem"), Some("soc"));
    let power = chart(&rig, "sensors.power_subsystem_power");
    assert_eq!((power.value("power"), power.update_every), (Some(3500), 1));
    let bands = chart(&rig, "sensors.temperature_histogram");
    let counts: i64 = bands.dimensions.iter().filter_map(|band| band.value).sum();
    assert_eq!((counts, bands.value("70")), (4, Some(1)));

    // what is left out of the summaries is a sensor all the same
    let rows = rows(&rig);
    let has = |id: &str| rows.iter().any(|(chart, ..)| chart == id);
    assert!(has("sensors.macos_smc_power_PHPB") && has("sensors.macos_iohid_temperature_PMU_tcal"));
    assert!(
        !has("sensors.macos_smc_temperature_TP1b") && !has("sensors.macos_smc_temperature_Tg05")
    );
    assert_eq!(rows.len(), 9);
}

#[test]
fn each_sensor_can_have_a_chart() {
    let options = [
        (SECTION, "per sensor temperature charts", "yes"),
        (SECTION, "per sensor voltage charts", "yes"),
        ("plugin:macos", "gpu", "no"),
    ];
    let (mut rig, _) = rig(
        &options,
        Mac {
            smc: vec![
                (b"Tg05", 70.25),
                (b"F0Ac", 1200.4),
                (b"VP0R", 12.0),
                (b"VP1R", 0.0),
            ],
            temperatures: Some(vec![
                service("gas gauge battery", b"TG0B", 30.0),
                service("gas gauge battery", b"TG1B", 31.0),
                service("als-temp", b"TALS", 33.0),
            ]),
            voltages: vec![
                service("PMU vbuck0", b"VP0R", 12.5),
                service("PMU vbuck1", b"VR1b", 0.8),
            ],
        },
    );
    rig.collect().unwrap();
    let fan = chart(&rig, "sensors.macos_smc_fan_F0Ac");
    assert_eq!((fan.value("input"), fan.update_every), (Some(1200), 10));
    assert_eq!((&*fan.title, &*fan.family), ("Fan 0 Current Speed", "Fan"));
    let graphics = chart(&rig, "sensors.macos_smc_temperature_Tg05");
    assert_eq!(graphics.value("input"), Some(70_250));
    for (label, value) in [
        ("driver", "AppleSMC"),
        ("subsystem", "gpu"),
        ("chip_id", "AppleSMC"),
        ("device", "AppleSMC"),
        ("feature", "Tg05"),
        ("sensor", "Tg05"),
        ("label", "GPU Die Temperature"),
        ("path", "AppleSMC/Tg05"),
        ("source", "smc"),
    ] {
        assert_eq!(graphics.label(label), Some(value), "{label}");
    }
    // several have one name
    let gauge = "sensors.macos_iohid_temperature_gas_gauge_battery_location_54473042";
    let gauge = chart(&rig, gauge);
    assert_eq!(
        (gauge.value("input"), gauge.update_every),
        (Some(30_000), 1)
    );
    let path = "IOHID/temperature/gas_gauge_battery_location_54473042";
    assert_eq!(gauge.label("path"), Some(path));
    assert!(
        rig.recorder
            .chart("sensors.macos_iohid_temperature_als-temp")
            .is_some()
    );
    // the voltage of the SMC is taken, and one that is zero is none
    chart(&rig, "sensors.macos_smc_voltage_VP0R");
    chart(&rig, "sensors.macos_iohid_voltage_PMU_vbuck1");
    assert!(
        rig.recorder
            .chart("sensors.macos_iohid_voltage_PMU_vbuck0")
            .is_none()
    );
    assert!(
        rig.recorder
            .chart("sensors.macos_smc_voltage_VP1R")
            .is_none()
    );
}

#[test]
fn a_source_that_is_gone_leaves_its_sensors_to_the_other() {
    let (mut rig, mac) = rig(
        &[(SECTION, "SMC sample every", "1")],
        Mac {
            smc: vec![(b"TP1b", 50.0)],
            temperatures: Some(vec![service("PMU tdie1", b"TP1b", 51.0)]),
            ..Mac::default()
        },
    );
    let iohid = "sensors.macos_iohid_temperature_PMU_tdie1";
    let smc = "sensors.macos_smc_temperature_TP1b";
    rig.collect().unwrap();
    assert_eq!(rows(&rig), [(iohid.into(), "ok".into(), Some(51.0))]);

    mac.borrow_mut().temperatures = None;
    assert!(rig.after(1).is_err() && rig.after(1).is_err());
    assert_eq!(rows(&rig), [(iohid.into(), "ok".into(), Some(51.0))]);
    assert!(rig.after(1).is_err());
    let missing = (iohid.into(), "missing".into(), None);
    assert_eq!(rows(&rig), [missing, (smc.into(), "ok".into(), Some(50.0))]);

    mac.borrow_mut().temperatures = Some(vec![service("PMU tdie1", b"TP1b", 52.0)]);
    rig.after(1).unwrap();
    assert_eq!(rows(&rig), [(iohid.into(), "ok".into(), Some(52.0))]);

    // without sensors the summaries end
    mac.borrow_mut().temperatures = Some(Vec::new());
    mac.borrow_mut().smc.clear();
    for _ in 0..3 {
        rig.after(1).unwrap();
    }
    assert_eq!(rig.recorder.live(), ["sensors.temperature_histogram"]);
}

/// By the options alone; whether the machine has sensors, `register` asks the SMC.
#[test]
fn the_function_is_not_wanted_without_a_source() {
    let wanted = |options: &[(&str, &str, &str)]| {
        let options = crate::MemoryOptions::new(options.iter().copied());
        is_wanted(&Setup::bare(options, "".into(), 1))
    };
    assert!(wanted(&[]) && wanted(&[(SECTION, "SMC sensors", "no")]));
    let neither = [
        (SECTION, "SMC sensors", "no"),
        (SECTION, "IOHID sensors", "no"),
    ];
    assert!(!wanted(&neither) && !wanted(&[(SECTION, "enabled", "no")]));
    assert!(!wanted(&[("plugin:macos", "sensors", "no")]));
}

#[test]
fn a_sensor_with_an_empty_name_has_the_label_of_its_kind() {
    let (mut rig, _) = rig(
        &[(SECTION, "per sensor temperature charts", "yes")],
        Mac {
            temperatures: Some(vec![service("", b"TP1b", 40.0)]),
            ..Mac::default()
        },
    );
    rig.collect().unwrap();
    let id = "sensors.macos_iohid_temperature_temperature_location_54503162";
    assert_eq!(chart(&rig, id).title, "IOHID Temperature Sensor");
}

/// A virtual machine has none.
#[test]
fn this_mac_has_sensors() {
    match Rig::start(&MODULE, Path::new(""), []) {
        Ok(mut rig) => {
            rig.collect().unwrap();
            rig.after(1).unwrap();
            assert!(
                rig.recorder
                    .chart("sensors.temperature_histogram")
                    .is_some()
            );
            assert!(rows(&rig).len() > 20);
        }
        Err(why) => assert!(!Smc::exists(), "{why}"),
    }
}
