// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

fn temperature(value: f64) -> Reading {
    Reading {
        record_id: 1,
        number: 2,
        sensor_type: 1,
        name: "CPU Temp".into(),
        state: State::Nominal,
        units: units::CELSIUS,
        reading_type: reading_type::DOUBLE,
        value: Some(Value::Real(value)),
    }
}

fn unreadable() -> Reading {
    Reading {
        state: State::Unknown,
        units: units::UNKNOWN,
        reading_type: reading_type::UNKNOWN,
        value: None,
        ..temperature(0.0)
    }
}

const KEY: &str = "i1_n2_t2_u1_CPU Temp";

fn at(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

fn keys(inventory: &Inventory) -> Vec<&str> {
    inventory.sensors().keys().map(String::as_str).collect()
}

#[test]
fn a_new_sensor_and_its_next_values() {
    let mut inventory = Inventory::default();
    inventory.update(vec![temperature(96.0005)], at(1));
    inventory.update(vec![temperature(97.5)], at(6));
    assert_eq!(keys(&inventory), [KEY]);
    let sensor = &inventory.sensors()[KEY];
    assert!(sensor.charts_value && sensor.charts_state);
    assert_eq!(sensor.value, Some((Value::Real(97.5), at(6))));
    assert_eq!(
        (sensor.divisor(), sensor.scaled(Value::Real(-1.2345))),
        (1000, -1234)
    );
    assert_eq!(
        (sensor.kind, sensor.component),
        ("Temperature", "Processor")
    );
}

#[test]
fn an_unreadable_round_keeps_the_sensor() {
    let mut inventory = Inventory::default();
    inventory.update(vec![temperature(50.0)], at(1));
    inventory.update(vec![unreadable()], at(6));
    assert_eq!(keys(&inventory), [KEY]);
    let sensor = &inventory.sensors()[KEY];
    assert_eq!((sensor.state, sensor.state_at), (State::Unknown, at(6)));
    assert_eq!(sensor.value, Some((Value::Real(50.0), at(1))));
}

#[test]
fn a_sensor_first_seen_unreadable_is_replaced() {
    let mut inventory = Inventory::default();
    inventory.update(vec![unreadable()], at(1));
    assert_eq!(keys(&inventory), ["i1_n2_t255_u255_CPU Temp"]);
    assert!(!inventory.sensors()[0].charts_value && inventory.sensors()[0].charts_state);
    inventory.update(vec![temperature(50.0)], at(6));
    assert_eq!(keys(&inventory), [KEY]);
}

#[test]
fn exclusions_names_and_what_says_nothing() {
    let mut inventory = Inventory::new(HashSet::from([1]), HashSet::from([3]));
    let nameless = Reading {
        record_id: 3,
        name: String::new(),
        units: units::PERCENT,
        ..temperature(1.0)
    };
    let nothing = Reading {
        sensor_type: TYPE_UNKNOWN,
        name: String::new(),
        ..unreadable()
    };
    inventory.update(vec![temperature(1.0), nameless, nothing], at(1));
    assert_eq!(keys(&inventory), [KEY, "i3_n2_t2_u7_UNNAMED"]);
    let sensors = inventory.sensors();
    assert!(!sensors[0].charts_value && sensors[0].charts_state);
    assert!(sensors[1].charts_value && !sensors[1].charts_state);
}

#[test]
fn a_unit_without_a_chart_has_only_states() {
    let mut inventory = Inventory::default();
    let none = Reading {
        units: 0,
        reading_type: reading_type::UNSIGNED,
        value: Some(Value::Unsigned(7)),
        ..temperature(0.0)
    };
    inventory.update(vec![none], at(1));
    assert!(inventory.sensors()[0].unit.is_none() && !inventory.sensors()[0].charts_value);
}
