// SPDX-License-Identifier: GPL-3.0-or-later
use nd_collect_framework::{ModuleDef, Start};
use nd_plugin::PluginSink;
use nd_plugin_test::{Bench, TestDaemon};

use super::*;
use crate::{
    bmc::{Reading, Value as Read, reading_type},
    collect::Feed,
    inventory::Inventory,
};

const MODULE: ModuleDef = ModuleDef::new(
    "freeipmi.plugin",
    "sensors",
    Start::Module(|_| unreachable!()),
);

/// The plugin runs every 5 seconds.
fn bench() -> Bench<SensorCharts> {
    let env = nd_plugin_test::env(&MODULE, 5, ());
    Bench::new(&env, SensorCharts::new(env.table(&SENSOR_CHARTS)))
}

fn update(bench: &mut Bench<SensorCharts>, sensors: &Sensors) {
    bench.run(|charts, cx| charts.update(cx, sensors));
}

fn reading(name: &str, record_id: i32, unit: i32, value: f64) -> Reading {
    Reading {
        record_id,
        number: record_id,
        sensor_type: 1,
        name: name.into(),
        state: State::Critical,
        units: unit,
        reading_type: reading_type::DOUBLE,
        value: Some(Read::Real(value)),
    }
}

fn running(every: u32, readings: Vec<Reading>, at: Duration) -> Sensors {
    let mut inventory = Inventory::default();
    inventory.update(readings, at);
    Sensors {
        feed: Feed {
            health: Health::Running,
            every,
            reads: 1,
            read_at: at,
            ..Feed::default()
        },
        inventory,
    }
}

#[test]
fn a_sensor_has_a_chart_of_its_state_and_one_of_its_value() {
    let mut bench = bench();
    let sensors = running(
        9,
        vec![reading("CPU Temp", 1, units::CELSIUS, 96.5)],
        bench.tick.uptime,
    );
    update(&mut bench, &sensors);

    let state = bench
        .recorder
        .chart("ipmi.sensor_state_i1_n1_t2_u1_CPU Temp")
        .unwrap();
    assert_eq!(state.context, "ipmi.sensor_state");
    assert_eq!((state.priority, state.update_every), (90010, 9));
    assert_eq!(
        (state.units.as_str(), state.family.as_str()),
        ("state", "states")
    );
    assert_eq!(
        (state.plugin.as_str(), state.module.as_str()),
        ("freeipmi.plugin", "sensors")
    );
    assert_eq!(state.label("sensor"), Some("CPU Temp"));
    assert_eq!(state.label("type"), Some("Temperature"));
    assert_eq!(state.label("component"), Some("Processor"));
    let samples = ["nominal", "warning", "critical", "unknown"].map(|d| state.value(d));
    assert_eq!(samples, [Some(0), Some(0), Some(1), Some(0)]);

    let value = bench
        .recorder
        .chart("ipmi.sensor_temperature_c_i1_n1_t2_u1_CPU Temp")
        .unwrap();
    assert_eq!(value.context, "ipmi.sensor_temperature_c");
    assert_eq!(value.title, "IPMI Sensor Temperature Celsius");
    assert_eq!(value.priority, 90011);
    let dimension = value.dimension("temperature").unwrap();
    assert_eq!(
        (dimension.value, dimension.multiplier, dimension.divisor),
        (Some(96500), 1, 1000)
    );
    assert_eq!(bench.recorder.live().len(), 2);
}

#[test]
fn every_unit_has_its_chart() {
    let mut bench = bench();
    let all = [
        units::CELSIUS,
        units::FAHRENHEIT,
        units::VOLTS,
        units::AMPS,
        units::RPM,
        units::WATTS,
        units::PERCENT,
        0,
    ];
    let readings = (1..)
        .zip(all)
        .map(|(id, unit)| reading("s", id, unit, 1.0))
        .collect();
    let sensors = running(5, readings, bench.tick.uptime);
    update(&mut bench, &sensors);
    let charts = bench.recorder.charts();
    assert_eq!(charts.len(), 8 + 7);
    let priorities: Vec<i32> = charts.values().map(|c| c.priority).collect();
    for priority in [90010, 90071, 90080] {
        assert!(priorities.contains(&priority), "{priority}");
    }
}

#[test]
fn a_reading_is_repeated_until_it_is_two_intervals_old() {
    let mut bench = bench();
    let id = "ipmi.sensor_state_i1_n1_t2_u1_a";
    let mut sensors = running(
        10,
        vec![reading("a", 1, units::CELSIUS, 1.0)],
        bench.tick.uptime,
    );
    // ticks of 5 seconds, reads that finish each 25 while 10 were measured
    for tick in 0..15 {
        if tick % 5 == 0 && tick > 0 {
            let at = bench.tick.uptime;
            sensors.feed.finished(at, Duration::from_secs(25));
            sensors
                .inventory
                .update(vec![reading("a", 1, units::CELSIUS, 2.0)], at);
        }
        update(&mut bench, &sensors);
        bench.pass(5);
    }
    // each once when it is new and once 10 seconds later
    assert_eq!(bench.recorder.chart(id).unwrap().updates, 6);
}

#[test]
fn each_round_has_a_sample_when_reads_finish_about_when_the_ticks_come() {
    let mut bench = bench();
    let one = || vec![reading("a", 1, units::CELSIUS, 1.0)];
    let start = bench.tick.uptime;
    let mut sensors = running(5, one(), start);
    update(&mut bench, &sensors);
    let finish = |sensors: &mut Sensors, at| {
        sensors.feed.finished(at, Duration::from_millis(300));
        sensors.inventory.update(one(), at);
    };
    let slip = Duration::from_millis(50);
    for round in 1..=20 {
        let tick = start + Duration::from_secs(5) * round;
        let is_late = round % 3 == 0;
        if !is_late {
            finish(&mut sensors, tick - slip);
        }
        // the ticks are not exact either
        bench.tick.uptime = tick - Duration::from_millis(u64::from(round % 2));
        update(&mut bench, &sensors);
        if is_late {
            finish(&mut sensors, tick + slip);
        }
    }
    let id = "ipmi.sensor_state_i1_n1_t2_u1_a";
    assert_eq!(bench.recorder.chart(id).unwrap().updates, 21);
}

#[test]
fn a_replaced_sensor_ends_its_chart_and_nothing_is_sent_unless_running() {
    let mut bench = bench();
    let unreadable = Reading {
        reading_type: reading_type::UNKNOWN,
        units: units::UNKNOWN,
        value: None,
        state: State::Unknown,
        ..reading("a", 1, 0, 0.0)
    };
    let mut sensors = running(5, vec![unreadable], bench.tick.uptime);
    sensors.feed.health = Health::Starting;
    update(&mut bench, &sensors);
    assert!(bench.recorder.charts().is_empty());

    sensors.feed.health = Health::Running;
    update(&mut bench, &sensors);
    assert_eq!(
        bench.recorder.live(),
        ["ipmi.sensor_state_i1_n1_t255_u255_a"]
    );

    bench.pass(5);
    let at = bench.tick.uptime;
    sensors.feed.finished(at, Duration::ZERO);
    sensors
        .inventory
        .update(vec![reading("a", 1, units::VOLTS, 12.0)], at);
    update(&mut bench, &sensors);
    assert_eq!(
        bench.recorder.live(),
        [
            "ipmi.sensor_state_i1_n1_t2_u3_a",
            "ipmi.sensor_voltage_i1_n1_t2_u3_a"
        ]
    );
}

#[test]
fn the_number_of_events_is_repeated_once_when_the_controller_hangs() {
    let env = nd_plugin_test::env(&MODULE, 5, ());
    let mut bench = Bench::new(&env, EventChart::new(&env.table(&EVENT_CHARTS)));
    let mut events = Events {
        feed: Feed {
            health: Health::Running,
            every: 30,
            reads: 1,
            read_at: bench.tick.uptime,
            ..Feed::default()
        },
        count: 3,
    };
    let ticks = |bench: &mut Bench<EventChart>, events: &Events| {
        for _ in 0..20 {
            bench.run(|chart, cx| chart.update(cx, events));
            bench.pass(5);
        }
        bench.recorder.chart("ipmi.events").unwrap()
    };
    let chart = ticks(&mut bench, &events);
    assert_eq!(
        (chart.context.as_str(), chart.priority, chart.update_every),
        ("ipmi.sel", 99002, 30)
    );
    assert_eq!((chart.value("events"), chart.updates), (Some(3), 2));
    events.feed.finished(bench.tick.uptime, Duration::ZERO);
    assert_eq!(ticks(&mut bench, &events).updates, 4);
}

/// What the daemon refuses would disable the plugin.
#[test]
fn the_daemon_takes_it() {
    let daemon = TestDaemon::new();
    let mut bench = bench().with_sink(PluginSink::to(daemon.clone()));
    for names in [&["CPU \"0\"", "Fan"][..], &["Fan"][..]] {
        let readings = names.iter().zip(1..);
        let readings = readings.map(|(name, id)| reading(name, id, units::CELSIUS, 40.5));
        let sensors = running(5, readings.collect(), bench.tick.uptime);
        update(&mut bench, &sensors);
        bench.pass(5);
    }
    // a state and a value of each: the two of the first round, and the fan with its new number
    assert_eq!(daemon.charts().len(), 6, "{:?}", daemon.charts());
}
