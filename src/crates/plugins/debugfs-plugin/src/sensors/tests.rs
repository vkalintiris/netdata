// SPDX-License-Identifier: GPL-3.0-or-later
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

use nd_plugin::{ChartType, PluginSink, Rig};
use nd_plugin_test::TestDaemon;

use super::*;

const CHIP: &str = "sys/class/hwmon/hwmon0";

fn write(host: &Path, file: &str, content: &str) {
    let path = host.join(CHIP).join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, format!("{content}\n")).unwrap();
}

fn host(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "name", "nct6775");
    for (file, content) in files {
        write(dir.path(), file, content);
    }
    dir
}

fn started(dir: &Path) -> Rig<Shared> {
    let mut rig = Rig::start(&MODULE, dir, []).unwrap();
    rig.collect().unwrap();
    rig
}

const TEMP: &str = "sensors.temperature_nct6775-virtual-0_temp1_CPU_Package";

#[test]
fn the_charts_of_a_temperature() {
    let dir = host(&[
        ("temp1_input", "45500"),
        ("temp1_label", "CPU Package"),
        ("temp1_max", "80000"),
        ("temp1_crit", "100000"),
    ]);
    let rig = started(dir.path());
    assert_eq!(
        rig.recorder.live(),
        [
            "sensors.temperature_histogram",
            &format!("{TEMP}_alarm"),
            &format!("{TEMP}_input"),
        ]
    );

    let input = rig.recorder.chart(&format!("{TEMP}_input")).unwrap();
    assert_eq!(input.context, "system.hw.sensor.temperature.input");
    assert_eq!(input.title, "Sensor Temperature");
    assert_eq!(
        (input.units.as_str(), input.family.as_str()),
        ("degrees Celsius", "Temperature")
    );
    assert_eq!(
        (input.plugin.as_str(), input.module.as_str()),
        ("debugfs", "sensors")
    );
    assert_eq!(input.priority, 70000);
    assert_eq!(input.value("input"), Some(455_000));
    assert_eq!(input.dimension("input").unwrap().divisor, 10_000);
    assert_eq!(input.label("feature"), Some("temp1"));
    assert_eq!(input.label("label"), Some("CPU Package"));
    assert_eq!(input.label("chip_id"), Some("nct6775-virtual-0"));
    assert_eq!(input.label("driver"), Some("nct6775"));
    // as the host knows it, without the prefix
    assert_eq!(input.label("path"), Some("/sys/class/hwmon/hwmon0"));

    let alarm = rig.recorder.chart(&format!("{TEMP}_alarm")).unwrap();
    assert_eq!(alarm.context, "system.hw.sensor.temperature.alarm");
    assert_eq!(alarm.title, "Sensor Temperature Alarm Status");
    assert_eq!((alarm.units.as_str(), alarm.priority), ("status", 70002));
    let ids: Vec<_> = alarm.dimensions.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(ids, ["clear", "warning", "critical", "fault"]);
    assert_eq!(alarm.value("clear"), Some(1));
}

#[test]
fn a_sensor_that_stops_answering_is_at_fault() {
    let dir = host(&[("fan1_input", "1200"), ("fan1_min", "300")]);
    let mut rig = started(dir.path());
    let input = "sensors.fan_nct6775-virtual-0_fan1_input";
    let alarm = "sensors.fan_nct6775-virtual-0_fan1_alarm";
    let updates = rig.recorder.chart(input).unwrap().updates;

    write(dir.path(), "fan1_input", "");
    rig.after(1).unwrap();
    let chart = rig.recorder.chart(alarm).unwrap();
    assert_eq!(
        (chart.value("fault"), chart.value("clear")),
        (Some(1), Some(0))
    );
    assert_eq!(rig.recorder.chart(input).unwrap().updates, updates);

    write(dir.path(), "fan1_input", "200");
    rig.after(1).unwrap();
    let chart = rig.recorder.chart(alarm).unwrap();
    assert_eq!(
        (chart.value("fault"), chart.value("warning")),
        (Some(0), Some(1))
    );
}

#[test]
fn a_chip_that_comes_back_is_taken_up_again() {
    let dir = host(&[("temp1_input", "40000"), ("temp1_max", "80000")]);
    let mut rig = started(dir.path());
    let alarm = "sensors.temperature_nct6775-virtual-0_temp1_alarm";
    let input = "sensors.temperature_nct6775-virtual-0_temp1_input";
    let seen = |rig: &Rig<Shared>| {
        let fault = rig.recorder.chart(alarm).unwrap().value("fault");
        (fault, rig.recorder.chart(input).unwrap().value("input"))
    };
    let chip = dir.path().join(CHIP);
    // another chip under the number is not taken for it
    fs::remove_dir_all(&chip).unwrap();
    write(dir.path(), "name", "tmp75");
    write(dir.path(), "temp1_input", "60000");
    for _ in 0..3 {
        rig.after(10).unwrap();
        assert_eq!(seen(&rig), (Some(1), Some(400_000)));
    }

    fs::remove_dir_all(&chip).unwrap();
    write(dir.path(), "name", "nct6775");
    write(dir.path(), "temp1_input", "90000");
    write(dir.path(), "temp1_max", "80000");
    rig.after(10).unwrap();
    assert_eq!(seen(&rig), (Some(0), Some(900_000)));
    // the limit that could not be read meanwhile counts again
    assert_eq!(rig.recorder.chart(alarm).unwrap().value("warning"), Some(1));
}

#[test]
fn a_chip_that_comes_back_under_another_number_is_known_by_its_device() {
    let dir = tempfile::tempdir().unwrap();
    let sys = dir.path().join("sys");
    fs::create_dir_all(sys.join("class/hwmon")).unwrap();
    fs::create_dir_all(sys.join("bus/platform")).unwrap();
    let add = |number: u32, device: &str, value: &str| {
        let device = sys.join("devices/platform").join(device);
        let chip = device.join(format!("hwmon/hwmon{number}"));
        fs::create_dir_all(&chip).unwrap();
        fs::write(chip.join("name"), "coretemp\n").unwrap();
        fs::write(chip.join("in0_input"), format!("{value}\n")).unwrap();
        symlink("../..", chip.join("device")).unwrap();
        let _ = symlink("../../../bus/platform", device.join("subsystem"));
        symlink(&chip, sys.join(format!("class/hwmon/hwmon{number}"))).unwrap();
    };
    let remove = |number: u32, device: &str| {
        fs::remove_dir_all(sys.join("devices/platform").join(device)).unwrap();
        fs::remove_file(sys.join(format!("class/hwmon/hwmon{number}"))).unwrap();
    };
    add(0, "first", "1000");
    let mut rig = started(dir.path());
    let id = "sensors.voltage_coretemp-isa-0000_in0_input";
    let value = |rig: &Rig<Shared>| rig.recorder.chart(id).unwrap().value("input");

    remove(0, "first");
    add(0, "second", "2000");
    rig.after(10).unwrap();
    rig.after(10).unwrap();
    assert_eq!(value(&rig), Some(10_000));

    add(1, "first", "3000");
    rig.after(10).unwrap();
    assert_eq!(value(&rig), Some(30_000));
}

#[test]
fn averages_and_switches() {
    let dir = host(&[("power1_average", "25000000"), ("intrusion0_alarm", "1")]);
    let rig = started(dir.path());
    let power = "sensors.power_nct6775-virtual-0_power1";
    let intrusion = "sensors.intrusion_nct6775-virtual-0_intrusion0";
    assert_eq!(
        rig.recorder.live(),
        [
            format!("{intrusion}_alarm"),
            format!("{power}_alarm"),
            format!("{power}_average"),
        ]
    );
    let average = rig.recorder.chart(&format!("{power}_average")).unwrap();
    assert_eq!(average.title, "Sensor Power Average");
    assert_eq!(average.value("average"), Some(250_000));
    let switch = rig.recorder.chart(&format!("{intrusion}_alarm")).unwrap();
    assert_eq!(switch.value("alarm"), Some(1));
}

#[test]
fn temperatures_are_counted_by_band() {
    let dir = host(&[
        ("temp1_input", "39999"),
        ("temp2_input", "40000"),
        ("temp3_input", "99000"),
        ("temp4_input", "100000"),
        ("temp5_input", "-5000"),
    ]);
    let rig = started(dir.path());
    let chart = rig.recorder.chart("sensors.temperature_histogram").unwrap();
    assert_eq!(chart.kind, ChartType::Heatmap);
    assert_eq!(chart.context, "system.hw.sensor.temperature.histogram");
    assert_eq!(chart.priority, 69990);
    let counts: Vec<_> = chart
        .dimensions
        .iter()
        .map(|d| (d.id.as_str(), d.value))
        .collect();
    let expected = [
        "40", "50", "60", "70", "80", "85", "90", "95", "100", "+Inf",
    ]
    .into_iter()
    .zip([2, 1, 0, 0, 0, 0, 0, 0, 1, 1].map(Some))
    .collect::<Vec<_>>();
    assert_eq!(counts, expected);
}

#[test]
fn two_chips_of_one_name_have_charts_of_their_own() {
    let dir = host(&[("in0_input", "1000")]);
    for (file, content) in [("name", "nct6775\n"), ("in0_input", "2000\n")] {
        let path = dir.path().join("sys/class/hwmon/hwmon1").join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    let rig = started(dir.path());
    let value = |id: &str| rig.recorder.chart(id).unwrap().value("input");
    assert_eq!(
        value("sensors.voltage_nct6775-virtual-0_in0_input"),
        Some(10_000)
    );
    assert_eq!(
        value("sensors.voltage_nct6775-virtual-0_in0_2_input"),
        Some(20_000)
    );
}

#[test]
fn a_faulty_sensor_sends_no_reading_and_is_not_counted() {
    let dir = host(&[("temp1_input", "45000"), ("temp1_fault", "1")]);
    let mut rig = started(dir.path());
    let chart = |rig: &Rig<Shared>, id: &str| rig.recorder.chart(id);
    let input = "sensors.temperature_nct6775-virtual-0_temp1_input";
    let alarm = "sensors.temperature_nct6775-virtual-0_temp1_alarm";
    let histogram = "sensors.temperature_histogram";
    assert!(chart(&rig, input).is_none());
    assert_eq!(chart(&rig, alarm).unwrap().value("fault"), Some(1));
    assert!(chart(&rig, histogram).is_none());

    write(dir.path(), "temp1_fault", "0");
    rig.after(1).unwrap();
    assert_eq!(chart(&rig, input).unwrap().value("input"), Some(450_000));
    assert_eq!(chart(&rig, histogram).unwrap().value("50"), Some(1));
}

#[test]
fn the_suffix_follows_the_device_not_the_number_of_this_boot() {
    let dir = tempfile::tempdir().unwrap();
    let sys = dir.path().join("sys");
    fs::create_dir_all(sys.join("class/hwmon")).unwrap();
    fs::create_dir_all(sys.join("bus/platform")).unwrap();
    // the second device was found first
    for (number, device, value) in [(0, "second", "2000"), (1, "first", "1000")] {
        let device = sys.join("devices/platform").join(device);
        let chip = device.join(format!("hwmon/hwmon{number}"));
        fs::create_dir_all(&chip).unwrap();
        fs::write(chip.join("name"), "coretemp\n").unwrap();
        fs::write(chip.join("in0_input"), format!("{value}\n")).unwrap();
        symlink("../..", chip.join("device")).unwrap();
        symlink("../../../bus/platform", device.join("subsystem")).unwrap();
        symlink(&chip, sys.join(format!("class/hwmon/hwmon{number}"))).unwrap();
    }
    let rig = started(dir.path());
    let value = |id: &str| rig.recorder.chart(id).unwrap().value("input");
    assert_eq!(
        value("sensors.voltage_coretemp-isa-0000_in0_input"),
        Some(10_000)
    );
    assert_eq!(
        value("sensors.voltage_coretemp-isa-0000_in0_2_input"),
        Some(20_000)
    );
}

#[test]
fn an_empty_label_leaves_the_name_of_the_feature_in_the_table() {
    let dir = host(&[("curr1_input", "1500"), ("curr1_label", "")]);
    let rig = started(dir.path());
    let answer = function::answer(&rig.setup.shared.sensors, "box", Instant::now());
    let json: serde_json::Value = serde_json::from_slice(&answer.body).unwrap();
    assert_eq!(json["data"][0][1], "curr1");
    // the id is that of a sensor with an empty label
    assert_eq!(
        json["data"][0][0],
        "sensors.curr_nct6775-virtual-0_curr1__input"
    );
}

#[test]
fn without_a_sensor_that_answers_the_module_is_off() {
    let dir = host(&[("temp1_input", "")]);
    assert!(Rig::start(&MODULE, dir.path(), []).is_err());
    let empty = tempfile::tempdir().unwrap();
    assert!(Rig::start(&MODULE, empty.path(), []).is_err());
    assert!(!Store::default().has_sensors(&empty.path().join("sys")));
}

#[test]
fn the_interval_grows_with_slow_sensors() {
    let millis = Duration::from_millis;
    assert_eq!(interval(1, millis(10)), 1);
    assert_eq!(interval(1, millis(200)), 1);
    assert_eq!(interval(1, millis(201)), 2);
    assert_eq!(interval(1, millis(1300)), 10);
    assert_eq!(interval(7, millis(1)), 10);
    assert_eq!(interval(2, Duration::from_secs(10_000)), 2);
}

#[test]
fn the_table_of_the_function() {
    let dir = host(&[("curr1_input", "1500"), ("intrusion0_alarm", "0")]);
    let rig = started(dir.path());
    let answer = function::answer(&rig.setup.shared.sensors, "box", Instant::now());
    assert_eq!(answer.status, 200);
    let json: serde_json::Value = serde_json::from_slice(&answer.body).unwrap();
    assert_eq!(json["hostname"], "box");
    assert_eq!(json["type"], "table");
    assert_eq!(json["default_sort_column"], "Label");
    let columns = json["columns"].as_object().unwrap();
    assert_eq!(columns.len(), 17);
    assert_eq!(columns["Chart"]["unique_key"], true);
    assert_eq!(columns["Power"]["index"], 16);
    let rows = json["data"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    let row = |kind: &str| rows.iter().find(|row| row[2] == kind).unwrap();
    let current = row("current");
    assert_eq!(current.as_array().unwrap().len(), 17);
    assert_eq!(current[0], "sensors.curr_nct6775-virtual-0_curr1_input");
    assert_eq!(current[1], "curr1");
    assert_eq!(current[4], "libsensors");
    assert_eq!(current[7], 1.5);
    assert_eq!(current[8], "A");
    assert_eq!(current[9], "ok");
    assert_eq!(current[15], 1.5);
    assert!(current[12].is_null());
    let intrusion = row("intrusion");
    assert_eq!(
        intrusion[0],
        "sensors.intrusion_nct6775-virtual-0_intrusion0_alarm"
    );
    assert!(intrusion[7].is_null());
}

#[test]
fn rows_that_no_pass_renews_are_not_given_out() {
    let dir = host(&[("temp1_input", "1000")]);
    let rig = started(dir.path());
    let status = |seconds| {
        let at = Instant::now() + Duration::from_secs(seconds);
        function::answer(&rig.setup.shared.sensors, "box", at).status
    };
    assert_eq!(status(5), 200);
    assert_eq!(status(11), 503);
}

/// What the daemon refuses would disable the plugin.
#[test]
fn the_daemon_takes_it() {
    let daemon = TestDaemon::new();
    let dir = host(&[("temp1_input", "45500"), ("temp1_label", "CPU \"0\"")]);
    let mut rig = Rig::start(&MODULE, dir.path(), [])
        .unwrap()
        .with_sink(PluginSink::to(daemon.clone()));
    rig.collect().unwrap();
    write(dir.path(), "temp1_input", "");
    rig.after(1).unwrap();
    assert_eq!(daemon.charts().len(), 3, "{:?}", daemon.charts());
}
