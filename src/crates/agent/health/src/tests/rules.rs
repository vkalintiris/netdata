// SPDX-License-Identifier: GPL-3.0-or-later
//! What is read from files and labels: rules, lookups, silencers.

use std::collections::HashMap;

use netdata_health_engine::engine::Status;
use serde_json::Value;

use crate::{
    Rounds,
    tests::{
        daemon::{Daemon, RAISED, directory},
        harness::{Setup, Stage, TestClock},
    },
};

/// How often alerts were made and removed.
fn made(daemon: &Daemon) -> (i64, i64) {
    let count = |status| {
        daemon.count(&format!(
            "SELECT count(*) FROM health_log_detail WHERE new_status = {status}"
        ))
    };
    (count(0), count(-2))
}

#[test]
fn only_a_label_that_a_rule_asks_for_makes_alerts_anew() {
    let directory = directory(&format!("{RAISED}host labels: room=a* b\n"));
    let mut daemon = Daemon::of(directory.path());
    let label = |daemon: &Daemon, name: &str, value: &str| {
        let changed = daemon.stage.local.change_labels(|labels| {
            labels.set(name, value, nd_model::LabelSource::AUTO);
        });
        assert!(changed);
    };
    // before the first round, as at a start
    daemon.chart.change_labels(|labels| {
        labels.set("place", "x", nd_model::LabelSource::AUTO);
    });
    assert!(
        daemon
            .chart
            .flags()
            .contains(nd_model::ChartFlags::PENDING_LABEL_RECHECK)
    );
    label(&daemon, "room", "a1");
    label(&daemon, "_is_parent", "false");
    daemon.run(5, 1);
    assert_eq!(made(&daemon), (1, 0));

    label(&daemon, "_is_parent", "true");
    label(&daemon, "_streams_to", "");
    daemon.run(5, 1);
    assert_eq!(made(&daemon), (1, 0));

    label(&daemon, "room", "b");
    daemon.run(5, 1);
    assert_eq!(made(&daemon), (2, 1));

    label(&daemon, "room", "c");
    daemon.run(5, 1);
    assert_eq!(made(&daemon), (2, 2));
    assert!(daemon.status().is_none());

    label(&daemon, "room", "a2");
    daemon.run(5, 1);
    assert_eq!(made(&daemon), (3, 2));
}

#[test]
fn a_new_rule_with_the_same_name_goes_on_with_its_numbers() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    for warning in 10..20 {
        daemon.run(3, 15);
        let rules = RAISED.replace("> 10", &format!("> {warning}"));
        std::fs::write(directory.path().join("health.d/a.conf"), rules).unwrap();
        daemon.stage.health.reload();
    }
    daemon.run(3, 15);
    assert_eq!(
        daemon.count("SELECT COUNT(DISTINCT alarm_id) FROM health_log"),
        1
    );
    let twice = "SELECT COUNT(*) FROM (SELECT 1 FROM health_log_detail GROUP BY alarm_event_id HAVING COUNT(*) > 1)";
    assert_eq!(daemon.count(twice), 0);
}

#[test]
fn silencers_are_kept_in_their_file() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    daemon.stage.health.manage(b"cmd=SILENCE&alarm=hi*");
    daemon.run(3, 1);
    daemon.run(3, 15);
    assert_eq!(daemon.status(), Some(Status::Warning));
    assert_eq!(daemon.told(), []);

    let mut daemon = Daemon::of(directory.path());
    let health = daemon.stage.health.clone();
    assert!(health.is_silenced(b"unittest", b"high", b"a.b", b"c"));
    assert!(!health.is_silenced(b"unittest", b"low", b"a.b", b"c"));
    health.manage(b"cmd=RESET");
    health.manage(b"cmd=DISABLE ALL");
    assert!(health.are_all_disabled());
    daemon.run(3, 15);
    assert_eq!(daemon.status(), Some(Status::Uninitialized));
    health.manage(b"cmd=RESET");
    daemon.run(3, 15);
    assert_eq!(daemon.told().len(), 1);
}

#[cfg(unix)] // a pipe of Unix
#[test]
fn a_pipe_in_place_of_a_file_does_not_block() {
    let directory = directory(RAISED);
    let settings = Daemon::of(directory.path()).stage.health.settings().clone();
    let silencers = netdata_health_engine::files::as_path(&settings.silencers_file);
    for pipe in [&*silencers, &directory.path().join("health.d/b.conf")] {
        std::fs::create_dir_all(pipe.parent().unwrap()).unwrap();
        let made = std::process::Command::new("mkfifo").arg(pipe).status();
        assert!(made.unwrap().success());
    }
    let mut daemon = Daemon::of(directory.path());
    daemon.run(3, 15);
    assert_eq!(daemon.status(), Some(Status::Warning));
    assert_eq!(daemon.told().len(), 1);
}

#[test]
fn a_file_as_notepad_of_windows_saves_it_is_read() {
    let rules = format!("\u{feff}{}", RAISED.replace('\n', "\r\n"));
    let directory = directory(&rules);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(3, 15);
    assert_eq!(daemon.status(), Some(Status::Warning));
}

/// Each method and each option, over samples that a daemon in C collected as well.
#[test]
fn lookups_have_the_values_of_c() {
    let recorded: Value =
        serde_json::from_str(include_str!("../../tests/fixtures/lookups.json")).unwrap();
    let list = |of: &Value, key: &str| of[key].as_array().unwrap().clone();
    let lookups = list(&recorded, "lookups");
    let rules: String = lookups
        .iter()
        .enumerate()
        .map(|(number, of)| {
            let text = |key: &str| of[key].as_str().unwrap();
            let (on, lookup) = (text("on"), text("lookup"));
            format!(
                "template: look{number}\non: {on}\nlookup: {lookup}\nevery: 1s\nwarn: $this > 0\n\n"
            )
        })
        .collect();
    let directory = directory(&rules);
    let clock = TestClock::at(0);
    let start = recorded["start_us"].as_u64().unwrap();
    let set = |second: u64, offset: i64| {
        let passed = (second * 1_000_000).saturating_add_signed(offset);
        clock.set(start + passed, 86_400_000_000 + passed);
    };
    set(0, 0);
    let stage = Stage::new(Setup {
        clock: clock.clone(),
        ..Setup::new(directory.path())
    });
    let mut charts: Vec<_> = list(&recorded, "charts")
        .iter()
        .map(|of| {
            let samples = list(of, "samples").into_iter().peekable();
            (stage.chart(&stage.local, of), samples)
        })
        .collect();
    let mut collect = |until: u64| {
        for (chart, samples) in &mut charts {
            let second = |sample: &Value| sample[0].as_u64().unwrap();
            while let Some(sample) = samples.next_if(|sample| second(sample) <= until) {
                set(second(&sample), 0);
                let dimensions = chart.dimensions();
                let ids = dimensions.iter().map(|dimension| &*dimension.id);
                let values: Vec<_> = ids
                    .zip(&sample.as_array().unwrap()[1..])
                    .filter_map(|(id, value)| Some((id, value.as_i64()?)))
                    .collect();
                let at = start + second(&sample) * 1_000_000;
                stage.collect_at_us(chart, at, &values);
            }
        }
    };
    let (mut rounds, mut compared) = (Rounds::default(), 0);
    for (place, round) in list(&recorded, "rounds").iter().enumerate() {
        let (second, is_after) = (round[0].as_u64().unwrap(), round[1].as_bool().unwrap());
        collect(second - u64::from(!is_after));
        set(second, if is_after { 1000 } else { -1000 });
        stage.health.round(&mut rounds);
        let values: HashMap<String, f64> = stage
            .local
            .charts()
            .iter()
            .flat_map(|chart| stage.health.alerts_of_chart(chart))
            .map(|alert| (alert.name, alert.value))
            .collect();
        for (number, of) in lookups.iter().enumerate() {
            let expected = &of["values"][place];
            if expected == "none" {
                continue;
            }
            let expected = expected.as_f64().unwrap_or(f64::NAN);
            let value = values[&format!("look{number}")];
            // The samples were some microseconds apart from their seconds, which a rate shows.
            let error = if of["on"] == "t.rates" { 1e-2 } else { 1e-9 };
            let is_near = (value - expected).abs() <= error * expected.abs();
            assert!(
                is_near || value.is_nan() && expected.is_nan(),
                "{of} at {second}: {value} instead of {expected}"
            );
            compared += 1;
        }
    }
    assert!(compared > 2000, "{compared}");
}
